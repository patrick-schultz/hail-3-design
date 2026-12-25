//! A scan returns what was written, in the order it declares, and what is not a dataset is an error.

use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Int32Array, Int64Array, ListArray, RecordBatch};
use arrow::compute::{concat_batches, take_record_batch};
use arrow::datatypes::Int64Type;
use hail_core::frames::{Action, FrameError, Places, ReadPart, Scheduled};
use hail_core::schedule::Metadata;
use hail_core::testing::frames::dataset;
use hail_core::testing::stored::denote;
use hail_core::testing::{Choices, generated};
use hail_core::types::{HailType, Name};
use proptest::prelude::*;

use super::source::five_by_four;
use super::stored::{PATH, block_on, engine, fields, new_dataset, new_table, store};
use crate::engine::EngineError;
use crate::lower::{Source, Step};
use crate::storage::{Datasets, NewDataset, StorageError};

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
            engine.frame(&Step { plan, width: 1 }).collect_partitioned().await.unwrap()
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
            engine.write(PATH, &new_table(&dataset, files)).await.unwrap();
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

/// Whether a key repeats is found when the table is written.
#[test]
fn a_table_that_repeats_a_key_cannot_be_looked_up_in() {
    let dataset = dataset(&mut Choices::new(vec![1; 300]));
    let mut table = new_table(&dataset, 1);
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
