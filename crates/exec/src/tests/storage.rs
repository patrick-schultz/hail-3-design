//! A scan returns what was written, in the order it declares, and what is not a dataset is an error.

use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Int32Array, Int64Array, ListArray, RecordBatch};
use arrow::compute::{concat_batches, take_record_batch};
use arrow::datatypes::{Int32Type, Int64Type};
use datafusion::logical_expr::{LogicalPlan, LogicalPlanBuilder, ident, lit};
use datafusion::physical_plan::metrics::{MetricValue, MetricsSet};
use datafusion::physical_plan::{collect_partitioned, displayable};
use hail_core::frames::{Action, Cuts, FrameError, Places, ReadPart, Scheduled};
use hail_core::schedule::Metadata;
use hail_core::testing::frames::dataset;
use hail_core::testing::stored::denote;
use hail_core::testing::{Choices, generated};
use hail_core::types::{HailType, Name, Value, from_arrow, key_order};
use proptest::prelude::*;

use super::source::five_by_four;
use super::stored::{PATH, block_on, engine, fields, new_dataset, new_table, store};
use crate::engine::{Engine, EngineError};
use crate::lower::{Source, Step};
use crate::storage::{Datasets, Format, NewDataset, StorageError, StoredFrame};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn a_scan_returns_the_fields_that_were_written(
        (dataset, picked) in generated(300, |c| {
            let dataset = dataset(c);
            let picked = [&dataset.rows, &dataset.entries].map(|frame| -> Vec<Name> {
                let names = fields(frame).into_iter().map(|(name, _)| name);
                names.filter(|_| c.below(2) == 1).collect()
            });
            (dataset, picked)
        }),
        files in 1..7_usize,
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
    ) {
        let engine = engine(partitions, batch_size);
        let found = block_on(async {
            let stored = store(&engine, &dataset, files).await.unwrap();
            let [rows, entries] = ["rows", "entries"].map(|name| stored.frame(name).unwrap());
            let [row, col] = ["row", "col"].map(|role| &entries.roles()[role]);
            let sources = [row.stored().unwrap().0.clone()].into();
            let datasets = Datasets::open(&engine, &sources).await.unwrap();
            assert_eq!(datasets.coordinates(row), dataset.extent("row"));
            assert_eq!(datasets.coordinates(col), dataset.extent("col"));
            // Without the few bytes that say which values are missing, and where strings start.
            let numbers = 4 * dataset.extent("row") as u64;
            assert!(datasets.bytes(&rows, &"rid".into()) >= numbers);
            let depths = numbers * dataset.extent("col") as u64;
            assert!(datasets.bytes(&entries, &"DP".into()) >= depths);
            assert!(datasets.is_in_lists(col) && !datasets.is_in_lists(row));

            let part = |frame, fields: &[Name], nested| ReadPart {
                frame,
                fields: fields.to_vec(),
                nested,
            };
            let every = ("col".into(), Places::Every(dataset.extent("col")));
            let parts = vec![
                part(rows, &picked[0], vec![]),
                part(entries, &picked[1], vec![every]),
            ];
            let read = Scheduled::read(&["row"], parts).unwrap();
            let plan = datasets.scan(&read).unwrap();
            engine.frame(&Step { plan, width: 1 }, None).collect_partitioned().await.unwrap()
        });

        let written = &new_dataset(&dataset, 1).files["row"][0];
        let names = picked.iter().flatten().map(|name| &**name);
        let written = written.project(
            &names.map(|name| written.schema().index_of(name).unwrap()).collect::<Vec<_>>()
        ).unwrap();
        let mut count = 0;
        for partition in &found {
            let Some(first) = partition.first() else { continue };
            let rows = concat_batches(&first.schema(), partition).unwrap();
            let coordinates = rows.column(0).as_primitive::<Int64Type>();
            prop_assert!(coordinates.values().is_sorted());
            let expected = take_record_batch(&written, coordinates).unwrap();
            for (found, expected) in rows.columns()[1..].iter().zip(expected.columns()) {
                prop_assert_eq!(found, expected);
            }
            count += rows.num_rows();
        }
        prop_assert_eq!(count, dataset.extent("row"));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    #[test]
    fn a_table_is_a_frame_that_holds_its_key(
        dataset in generated(300, dataset),
        files in 1..4_usize,
        partitions in 1..4_usize,
    ) {
        let engine = engine(partitions, 2);
        let (table, found) = block_on(async {
            engine.write(PATH, &new_table(&dataset, "T", &dataset.table, files)).await.unwrap();
            let table = engine.open(PATH).await.unwrap().frame("rows").unwrap();
            let found = engine.collect(&Action::Collect(table.clone())).await.unwrap();
            (table, denote(&found.batches, &found.layout).unwrap())
        });
        prop_assert_eq!(table.unique_key().unwrap(), [("name".into(), HailType::Str)]);
        prop_assert!(dataset.rows.lookup(&["gene".into()], &table, "at").is_ok());
        let source = dataset.table.only_role().unwrap().1.stored().unwrap();
        prop_assert_eq!(found, dataset.read(&source.0, &"T".into()));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// A partition has the rows of its range and no others, whatever files they are in.
    #[test]
    fn a_scan_in_ranges_returns_each_row_in_its_range(
        (dataset, at) in generated(300, |c| {
            let dataset = dataset(c);
            // Some of the cuts are keys that rows have.
            let written = new_dataset(&dataset, 1);
            let (rows, key) = (&written.files["row"][0], &written.keys["row"]);
            let length = 1 + c.below(key.len());
            let mut cut = || -> Vec<Value> {
                let row = c.below(2 * rows.num_rows() + 1);
                if row < rows.num_rows() {
                    let types = [HailType::Int32, HailType::Str];
                    let fields = key[..length].iter().zip(types);
                    let field = |(name, ty): (&Name, _)| {
                        let column = rows.column_by_name(name).unwrap().slice(row, 1);
                        from_arrow(&ty, column.as_ref())[0].clone()
                    };
                    return fields.map(field).collect();
                }
                let number = Value::Int32(i32::try_from(c.below(7)).unwrap());
                let text = c.pick(&["", "a", "b"]);
                [number, Value::Str((*text).into())][..length].to_vec()
            };
            let mut at: Vec<_> = (0..4).map(|_| cut()).collect();
            at.sort_by(|a, b| key_order(a, b));
            at.dedup();
            (dataset, at)
        }),
        files in 1..7_usize,
        batch_size in 1..4_usize,
        reads_key in any::<bool>(),
    ) {
        let engine = engine(2, batch_size);
        let written = new_dataset(&dataset, 1).files["row"][0].clone();
        let part = |frame| ReadPart {
            frame,
            fields: vec!["rid".into(), "gene".into()],
            nested: vec![],
        };
        let found = block_on(async {
            let stored = store(&engine, &dataset, files).await.unwrap();
            let rows = stored.frame("rows").unwrap();
            let sources = [rows.roles()["row"].stored().unwrap().0.clone()].into();
            let datasets = Datasets::open(&engine, &sources).await.unwrap();
            let read = Scheduled::read(&["row"], vec![part(rows)]).unwrap();
            let length = at[0].len();
            let by = ["rid", "gene"][..length].iter().map(|name| (*name).into()).collect();
            let cuts = Cuts { by, at: at.clone() };
            let plan = datasets.scan(&read.cut(cuts).unwrap()).unwrap();
            // The operator needs the key, whether or not the plan reads it.
            let columns = if reads_key { vec!["row", "gene", "rid"] } else { vec!["row", "gene"] };
            let plan = LogicalPlanBuilder::from(plan)
                .project(columns.into_iter().map(ident)).unwrap().build().unwrap();
            engine.frame(&Step { plan, width: 1 }, None).collect_partitioned().await.unwrap()
        });
        prop_assert_eq!(found.len(), at.len() + 1);
        let ids = from_arrow(&HailType::Int32, written.column_by_name("rid").unwrap());
        let texts = from_arrow(&HailType::Str, written.column_by_name("gene").unwrap());
        let mut rows = Vec::new();
        for (i, partition) in found.iter().enumerate() {
            for batch in partition {
                let numbers = batch.column(0).as_primitive::<Int64Type>().values();
                for number in numbers {
                    let row = usize::try_from(*number).unwrap();
                    let key = [ids[row].clone(), texts[row].clone()];
                    let key = &key[..at[0].len()];
                    let is_after = i == 0 || key_order(key, &at[i - 1]).is_ge();
                    let is_before = i == at.len() || key_order(key, &at[i]).is_lt();
                    prop_assert!(is_after && is_before, "{key:?} is in {i}");
                }
                rows.extend_from_slice(numbers);
            }
        }
        let every = i64::try_from(written.num_rows()).unwrap();
        prop_assert_eq!(rows, (0..every).collect::<Vec<_>>());
    }
}

/// The scan of a file with these numbers, which are in order, as ranges between some.
async fn scan_numbers(
    engine: &Engine,
    format: Format,
    numbers: impl IntoIterator<Item = i32>,
    cuts: impl IntoIterator<Item = i32>,
) -> LogicalPlan {
    let numbers = Int32Array::from_iter_values(numbers);
    let column = ("x", Arc::new(numbers) as ArrayRef, true);
    let rows = RecordBatch::try_from_iter_with_nullable([column]).unwrap();
    let frame = StoredFrame {
        top: "row".into(),
        nested: None,
        fields: vec![("x".into(), HailType::Int32)],
    };
    let new = NewDataset {
        format,
        frames: [("rows".into(), frame)].into(),
        keys: [("row".into(), vec!["x".into()])].into(),
        col_key: vec![],
        files: [("row".into(), vec![rows])].into(),
        strips: None,
    };
    engine.write(PATH, &new).await.unwrap();
    let frame = engine.open(PATH).await.unwrap().frame("rows").unwrap();
    let sources = [frame.roles()["row"].stored().unwrap().0.clone()].into();
    let datasets = Datasets::open(engine, &sources).await.unwrap();
    let part = ReadPart {
        frame,
        fields: vec!["x".into()],
        nested: vec![],
    };
    let at = cuts.into_iter().map(|cut| vec![Value::Int32(cut)]);
    let cuts = Cuts {
        by: vec!["x".into()],
        at: at.collect(),
    };
    let read = Scheduled::read(&["row"], vec![part]).unwrap();
    datasets.scan(&read.cut(cuts).unwrap()).unwrap()
}

/// Writes a file of 5 times 4,096 rows, reads it in 5 ranges that start 1,000 rows later than those, and
/// gives what the scan counted.
fn counted_in_ranges(format: Format) -> MetricsSet {
    let engine = engine(5, 8192);
    block_on(async {
        let cuts = (1..5).map(|i| i * 4096 + 1000);
        let plan = scan_numbers(&engine, format, 0..5 * 4096, cuts).await;
        let frame = engine.frame(&Step { plan, width: 1 }, None);
        let context = Arc::new(frame.task_ctx());
        let plan = frame.create_physical_plan().await.unwrap();
        let found = collect_partitioned(Arc::clone(&plan), context)
            .await
            .unwrap();
        let rows = found.iter().flatten().map(RecordBatch::num_rows);
        assert_eq!(rows.sum::<usize>(), 5 * 4096);
        plan.children()[0].metrics().unwrap()
    })
}

/// Also in a filter that the scan is given: Vortex would fail where a sum overflows.
#[test]
fn a_sum_in_a_filter_of_a_scan_wraps_around() {
    for format in Format::in_this_build() {
        let engine = engine(2, 8192);
        let found = block_on(async {
            let numbers = [-5, 1, 7, i32::MAX - 1, i32::MAX];
            let plan = scan_numbers(&engine, format, numbers, [7]).await;
            let x = || ident("x");
            let plan = LogicalPlanBuilder::from(plan).filter((x() + x()).lt(lit(0)));
            let plan = plan.unwrap().build().unwrap();
            let frame = engine.frame(&Step { plan, width: 1 }, None);
            let plan = frame.create_physical_plan().await.unwrap();
            let shown = displayable(plan.as_ref()).indent(false).to_string();
            assert!(!shown.contains("FilterExec"), "the scan has it: {shown}");
            frame.collect().await.unwrap()
        });
        let rows = concat_batches(&found[0].schema(), &found).unwrap();
        let found = rows.column_by_name("x").unwrap();
        let found = found.as_primitive::<Int32Type>().values();
        assert_eq!(**found, [-5, i32::MAX - 1, i32::MAX], "{format:?}");
    }
}

/// Each row group has a cut through it, so a range is in two of them, but for the last one.
#[test]
fn a_range_reads_the_row_groups_it_is_in() {
    let metrics = counted_in_ranges(Format::Parquet);
    let metrics = metrics.iter().map(|metric| metric.value());
    let groups = metrics.filter_map(|metric| match metric {
        MetricValue::PruningMetrics {
            name,
            pruning_metrics,
        } if name == "row_groups_pruned_statistics" => Some(pruning_metrics.matched()),
        _ => None,
    });
    assert_eq!(groups.sum::<usize>(), 9);
}

/// The scan of a range takes the range as its filter, and gives its rows and no others.
#[test]
#[cfg(feature = "vortex")]
fn a_range_of_a_vortex_file_is_all_that_its_scan_gives() {
    let metrics = counted_in_ranges(Format::Vortex);
    assert_eq!(metrics.output_rows(), Some(5 * 4096));
}

/// It is not read as something else, or written.
#[test]
#[cfg(not(feature = "vortex"))]
fn a_format_that_is_not_in_this_build_is_an_error() {
    let engine = engine(2, 2);
    let new = NewDataset {
        format: Format::Vortex,
        ..new_dataset(&dataset(&mut Choices::new(vec![1; 300])), 2)
    };
    let error = block_on(engine.write(PATH, &new)).unwrap_err();
    assert!(
        matches!(error, StorageError::NotInThisBuild(Format::Vortex)),
        "{error}"
    );
}

/// Whether a key repeats is found when the table is written.
#[test]
fn a_table_that_repeats_a_key_cannot_be_looked_up_in() {
    let dataset = dataset(&mut Choices::new(vec![1; 300]));
    let mut table = new_table(&dataset, "T", &dataset.table, 1);
    let rows = table.files["row"][0].clone();
    let last = rows.slice(rows.num_rows() - 1, 1);
    table.files.insert("row".into(), vec![rows, last]);
    let table = block_on(async {
        let engine = engine(1, 2);
        engine.write(PATH, &table).await.unwrap();
        engine.open(PATH).await.unwrap().frame("rows").unwrap()
    });
    assert!(matches!(
        table.unique_key(),
        Err(FrameError::RepeatedKey(_))
    ));
}

/// What writing a dataset gives, after a change to it.
fn write(change: impl FnOnce(&mut NewDataset)) -> Result<(), StorageError> {
    let mut dataset = new_dataset(&five_by_four(), 2);
    change(&mut dataset);
    block_on(engine(1, 10).write(PATH, &dataset))
}

fn replace(rows: &mut RecordBatch, name: &str, column: ArrayRef) {
    let mut columns = rows.columns().to_vec();
    columns[rows.schema().index_of(name).unwrap()] = column;
    *rows = RecordBatch::try_new(rows.schema(), columns).unwrap();
}

#[test]
fn a_dataset_that_would_not_read_back_is_not_written() {
    assert!(write(|_| {}).is_ok());

    let short = write(|dataset| {
        let file = &mut dataset.files.get_mut("row").unwrap()[1];
        let lists = file["DP"].as_list::<i32>();
        let field = arrow::datatypes::Field::new_list_field(lists.value_type(), true);
        let one_each = arrow::buffer::OffsetBuffer::from_lengths(vec![1; lists.len()]);
        let values = lists.values().slice(0, lists.len());
        let lists = ListArray::new(Arc::new(field), one_each, values, None);
        replace(file, "DP", Arc::new(lists));
    });
    assert!(
        matches!(short, Err(StorageError::WrongLength { expected: 4, .. })),
        "{short:?}"
    );

    let unsorted = write(|dataset| dataset.files.get_mut("row").unwrap().reverse());
    assert!(
        matches!(unsorted, Err(StorageError::NotSorted(_))),
        "{unsorted:?}"
    );

    let missing = write(|dataset| {
        dataset.files.get_mut("col").unwrap()[0].remove_column(0);
    });
    assert!(
        matches!(missing, Err(StorageError::MissingColumn(_))),
        "{missing:?}"
    );

    let no_columns = write(|dataset| {
        dataset.files.remove("col");
    });
    assert!(
        matches!(no_columns, Err(StorageError::NoCoordinates(_))),
        "{no_columns:?}"
    );

    let wrong_type = write(|dataset| {
        let file = &mut dataset.files.get_mut("col").unwrap()[0];
        let numbers = Arc::new(Int64Array::from(vec![1; file.num_rows()]));
        let schema = arrow::datatypes::Schema::new(vec![arrow::datatypes::Field::new(
            "pop",
            arrow::datatypes::DataType::Int64,
            true,
        )]);
        let mut columns = file.columns().to_vec();
        let i = file.schema().index_of("pop").unwrap();
        columns[i] = numbers;
        let mut fields = file.schema().fields().to_vec();
        fields[i] = Arc::clone(&schema.fields()[0]);
        *file =
            RecordBatch::try_new(arrow::datatypes::Schema::new(fields).into(), columns).unwrap();
    });
    assert!(
        matches!(wrong_type, Err(StorageError::Arrow(_))),
        "{wrong_type:?}"
    );
}

#[test]
fn rows_with_the_same_key_are_ties() {
    let engine = engine(1, 10);
    let mut dataset = new_dataset(&five_by_four(), 1);
    let file = &mut dataset.files.get_mut("row").unwrap()[0];
    replace(file, "rid", Arc::new(Int32Array::from(vec![1, 2, 2, 3, 4])));
    let stored = block_on(async {
        engine.write(PATH, &dataset).await.unwrap();
        engine.open(PATH).await.unwrap()
    });
    let rows = stored.frame("rows").unwrap();
    let kind = rows.roles()["row"].kind();
    assert!(format!("{kind:?}").contains("ties: true"), "{kind:?}");
}

#[test]
fn a_dataset_is_the_one_that_was_opened_or_an_error() {
    let (first, second) = (engine(1, 10), engine(1, 10));
    let dataset = five_by_four();
    block_on(async {
        let missing = first.open(PATH).await.unwrap_err();
        assert!(matches!(missing, StorageError::NotFound(_)), "{missing}");
        let stored = store(&first, &dataset, 1).await.unwrap();
        let again = store(&first, &dataset, 1).await.unwrap_err();
        assert!(matches!(again, StorageError::AlreadyExists(_)), "{again}");

        // The second engine has another dataset at the same path.
        store(&second, &dataset, 1).await.unwrap();
        let action = Action::Collect(stored.frame("rows").unwrap());
        assert!(first.collect(&action).await.is_ok());
        let replaced = second.collect(&action).await.unwrap_err();
        let is_replaced = matches!(replaced, EngineError::Storage(StorageError::Replaced(_)));
        assert!(is_replaced, "{replaced}");
    });
}
