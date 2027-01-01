//! A small VDS that is written and read strip by strip, and dense calls made from it.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

use arrow::array::{Array, AsArray, Int32Array, RecordBatch, UInt64Array};
use arrow::compute::take_record_batch;
use arrow::datatypes::{Int32Type, Int64Type};
use datafusion::datasource::provider_as_source;
use datafusion::logical_expr::LogicalPlanBuilder;
use datafusion::object_store::memory::InMemory;
use datafusion::physical_plan::display::DisplayableExecutionPlan;
use hail_core::expr::Expr;
use hail_core::frames::{Action, Frame, FrameKind, ScheduledAction, SourceId};
use hail_core::hail2::{Axis, COVERED, MatrixTable, PRESENT, VariantDataset};
use hail_core::layout::{Coord, Layout, Rows, Stored, StoredField};
use hail_core::model::{ModelField, ModelFrame, OnError, eval};
use hail_core::schedule::{ScheduleError, stored_frame};
use hail_core::testing::frames::{Dataset, dataset, same};
use hail_core::testing::hail2::{Method, Named, Reference, annotate, field, keep, pipeline_on};
use hail_core::testing::sparse::key;
use hail_core::testing::stored::{denote, denote_sparse, materialize_sparse};
use hail_core::testing::{Choices, generated};
use hail_core::types::{HailType, Name, Value, from_arrow};
use proptest::prelude::*;

use super::distributed::{FATES, SCRATCH, Workers, left_in};
use super::source::prints_its_stored_plans;
use super::stored::{PATH, block_on, engine, engine_on, fields, new_dataset, store_tables};
use crate::df_ext::column;
use crate::engine::{Engine, EngineError, PlanError};
use crate::lower::{LowerError, Step, lower};
use crate::storage::{Datasets, NewDataset, NewSparse, NewStrips, StorageError, StoredDataset};

/// A dataset with calls and reference data, and how to store it.
#[derive(Clone, Debug)]
pub(super) struct Case {
    pub(super) dataset: Dataset,
    calls: Frame,
    blocks: Frame,
    /// The first locus of each strip but the first.
    edges: Vec<i32>,
    /// The first strip of each partition but the first.
    cuts: Vec<usize>,
    /// The places to cut runs at, and to move the stored rows by.
    seeds: Vec<usize>,
}

pub(super) fn case(choices: &mut Choices) -> Case {
    let mut some = |from: usize, to: usize| -> Vec<usize> {
        (from..to).filter(|_| choices.one_in(3)).collect()
    };
    let edges = some(2, 7);
    let cuts = some(1, edges.len() + 1);
    let seeds = (0..8).map(|_| choices.below(8)).collect();
    let (dataset, calls, blocks) = dataset(choices).with_variants(choices);
    let edges = edges.into_iter().map(|edge| i32::try_from(edge).unwrap());
    Case {
        dataset,
        calls,
        blocks,
        edges: edges.collect(),
        cuts,
        seeds,
    }
}

impl Case {
    /// The dataset in three strips.
    pub(super) fn in_threes(dataset: Dataset, calls: Frame, blocks: Frame) -> Case {
        Case {
            dataset,
            calls,
            blocks,
            edges: vec![2, 4],
            cuts: vec![],
            seeds: vec![0; 8],
        }
    }

    /// The same with alleles, and calls that count them among those that each entry has.
    pub(super) fn with_alleles(mut self, choices: &mut Choices) -> Case {
        (self.dataset, self.calls) = self.dataset.with_alleles(choices);
        self
    }

    pub(super) fn data(&self, name: &str) -> ModelFrame {
        let source = SourceId {
            path: "vds".into(),
            version: "1".into(),
        };
        self.dataset.read(&source, &name.into())
    }

    /// The rows of a sparse frame, with runs cut at places of no meaning, in no order.
    fn sparse(&self, name: &str, frame: &Frame, flag: &str, last: (&str, Coord)) -> NewSparse {
        let has_runs = last.1 == Coord::Run;
        let all = fields(frame).into_iter();
        let fields: Vec<_> = all.filter(|(name, _)| **name != *flag).collect();
        let field = |(name, ty): &(Name, HailType)| StoredField {
            name: name.clone(),
            value: ty.clone(),
            nested: vec![],
            fill: Some(Value::NA),
            stored: Stored::Column,
        };
        let flag_field = StoredField {
            fill: Some(Value::Bool(false)),
            stored: Stored::Constant(Value::Bool(true)),
            ..field(&(flag.into(), HailType::Bool))
        };
        let layout = Layout {
            top: vec![("col".into(), Coord::Position), (last.0.into(), last.1)],
            rows: Rows::Some,
            fields: fields.iter().map(field).chain([flag_field]).collect(),
        };
        let mut stored = materialize_sparse(&self.data(name), &layout);
        if has_runs {
            stored = self.recut(&stored);
        }
        let count = stored.num_rows();
        let mut order: Vec<usize> = (0..count).collect();
        order.sort_by_key(|i| (self.seeds[i % 8] + i / 3, *i));
        let order = UInt64Array::from_iter_values(order.into_iter().map(|i| i as u64));
        NewSparse {
            name: name.into(),
            flag: flag.into(),
            fields,
            stored: take_record_batch(&stored, &order).unwrap(),
        }
    }

    /// The same runs, some of them as two that touch.
    fn recut(&self, runs: &RecordBatch) -> RecordBatch {
        let [lo, hi] = [1, 2].map(|i| runs.column(i).as_primitive::<Int32Type>().values());
        let (mut rows, mut starts, mut ends) = (vec![], vec![], vec![]);
        for row in 0..runs.num_rows() {
            let inside = lo[row] + 1..hi[row];
            let cut = lo[row] + i32::try_from(self.seeds[row % 8]).unwrap();
            let cuts = Some(cut).filter(|cut| inside.contains(cut));
            let mut start = lo[row];
            for end in cuts.into_iter().chain([hi[row]]) {
                rows.push(row as u64);
                starts.push(start);
                ends.push(end);
                start = end;
            }
        }
        let recut = take_record_batch(runs, &UInt64Array::from(rows)).unwrap();
        let mut columns = recut.columns().to_vec();
        columns[1] = Arc::new(Int32Array::from(starts));
        columns[2] = Arc::new(Int32Array::from(ends));
        RecordBatch::try_new(recut.schema(), columns).unwrap()
    }

    fn new_dataset(&self) -> NewDataset {
        let mut new = new_dataset(&self.dataset, 1);
        let rows = new.files["row"][0].clone();
        let locus = &new.keys["row"][0];
        let loci = rows.column_by_name(locus).unwrap();
        let loci = loci.as_primitive::<Int32Type>();
        let strip_of = |row: usize| match loci.is_null(row) {
            true => self.edges.len(),
            false => {
                let edges = self.edges.iter();
                edges.filter(|edge| **edge <= loci.value(row)).count()
            }
        };
        let strips: Vec<usize> = (0..loci.len()).map(strip_of).collect();
        let file = |strip: usize| {
            let start = strips.partition_point(|of| *of < strip);
            let end = strips.partition_point(|of| *of <= strip);
            rows.slice(start, end - start)
        };
        let files = (0..=self.edges.len()).map(file).collect();
        new.files.insert("row".into(), files);
        let genome = self.blocks.roles()["genome"].domain().unwrap().clone();
        new.strips = Some(NewStrips {
            rows: "row".into(),
            cols: "col".into(),
            genome: ("genome".into(), genome),
            edges: self.edges.clone(),
            calls: self.sparse("V", &self.calls, PRESENT, ("row", Coord::Position)),
            reference: self.sparse("B", &self.blocks, COVERED, ("genome", Coord::Run)),
        });
        new
    }

    async fn dense_mt(&self, engine: &Engine) -> MatrixTable {
        let stored = self.store(engine).await.unwrap();
        let frame = |name: &str| stored.frame(name).unwrap();
        let [rows, cols, calls, blocks] = ["rows", "cols", "V", "B"].map(frame);
        let vds = VariantDataset::new(rows, cols, calls, blocks, vec![]);
        vds.unwrap().to_dense_mt().unwrap()
    }

    pub(super) async fn store(&self, engine: &Engine) -> Result<StoredDataset, StorageError> {
        engine.write(PATH, &self.new_dataset()).await?;
        engine.open(PATH).await
    }

    /// The value of a field and whether there is an entry, for each row and column: the call, or the block
    /// that covers the locus.
    fn dense(&self, name: &str) -> Vec<Vec<(Value, bool)>> {
        let [calls, blocks] = ["V", "B"].map(|name| self.data(name));
        let value = |frame: &ModelFrame, name: &str, cell: usize| match &frame.fields[name] {
            ModelField::Values(values) => values[cell].clone(),
            ModelField::Index(_) => panic!("{name} is an index field"),
        };
        let new = new_dataset(&self.dataset, 1);
        let loci = new.files["row"][0].column_by_name(&new.keys["row"][0]);
        let loci = from_arrow(&HailType::Int32, loci.unwrap());
        let length = blocks.extents["genome"];
        let yes = Value::Bool(true);
        let cell = |(row, locus): (usize, &Value), col: usize| {
            let call = col * loci.len() + row;
            if value(&calls, PRESENT, call) == yes {
                return (value(&calls, name, call), true);
            }
            let point = match locus {
                Value::Int32(locus) => usize::try_from(*locus - 1).ok(),
                _ => None,
            };
            let point = point.filter(|point| *point < length);
            let block = point.map(|point| col * length + point);
            let block = block.filter(|block| value(&blocks, COVERED, *block) == yes);
            block.map_or((Value::NA, false), |block| {
                (value(&blocks, name, block), true)
            })
        };
        let cols = calls.extents["col"];
        let rows = loci.iter().enumerate();
        rows.map(|row| (0..cols).map(|col| cell(row, col)).collect())
            .collect()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn a_vds_is_read_back_strip_by_strip(case in generated(700, case), batch_size in 1..5_usize) {
        let engine = engine(2, batch_size);
        let stored = block_on(case.store(&engine)).unwrap();
        prop_assert_eq!(stored.strips(), Some(case.edges.len() + 1));
        for (name, frame) in [("V", &case.calls), ("B", &case.blocks)] {
            // The flag is last, wherever the generator put it.
            let of = |frame: &Frame| fields(frame).into_iter().collect::<HashMap<_, _>>();
            let found = stored.frame(name).unwrap();
            prop_assert_eq!(of(&found), of(frame));
            prop_assert!(found.roles().keys().eq(frame.roles().keys()));

            let (layout, table) = stored.in_strips(&name.into(), &case.cuts).unwrap();
            let plan = LogicalPlanBuilder::scan("t", provider_as_source(table), None);
            let plan = plan.unwrap().build().unwrap();
            let step = Step { plan, width: 1 };
            let found = block_on(engine.frame(&step, None).collect_partitioned()).unwrap();
            prop_assert_eq!(found.len(), case.cuts.len() + 1);
            for (i, partition) in found.iter().enumerate() {
                for strip in partition.iter().flat_map(|batch| {
                    batch.column(0).as_primitive::<Int64Type>().values().to_vec()
                }) {
                    let strip = usize::try_from(strip).unwrap();
                    prop_assert_eq!(case.cuts.partition_point(|cut| *cut <= strip), i);
                }
            }
            let expected = case.data(name);
            // How many lists there are, and what is in the last column of them.
            let count = |parts: &[Vec<RecordBatch>]| -> (usize, usize) {
                let batches = parts.iter().flatten();
                let of_batch = batches.map(|batch| {
                    let lists = batch.columns().last().unwrap().as_list::<i32>();
                    (lists.len(), lists.offsets().lengths().sum::<usize>())
                });
                of_batch.fold((0, 0), |all, one| (all.0 + one.0, all.1 + one.1))
            };
            let counts = count(&found);
            let found = denote_sparse(&found.concat(), &layout, &expected.extents);
            prop_assert_eq!(found, Ok(expected));

            // They are the same if nothing says which columns they are of, and a filter is of lists.
            let (_, table) = stored.in_strips(&name.into(), &case.cuts).unwrap();
            let last = table.schema().fields().len() - 1;
            let is_list = column(table.schema().field(last).name()).is_not_null();
            let plan = LogicalPlanBuilder::scan("t", provider_as_source(table), Some(vec![last]));
            let plan = plan.unwrap();
            for plan in [plan.clone(), plan.filter(is_list).unwrap()] {
                let step = Step { plan: plan.build().unwrap(), width: 1 };
                let found = block_on(engine.frame(&step, None).collect_partitioned()).unwrap();
                prop_assert_eq!(count(&found), counts);
            }
        }
        let rows = stored.in_strips(&"row".into(), &case.cuts).unwrap().1;
        let plan = LogicalPlanBuilder::scan("t", provider_as_source(rows), None);
        let step = Step { plan: plan.unwrap().build().unwrap(), width: 1 };
        let rows = block_on(engine.frame(&step, None).collect_partitioned()).unwrap();
        let numbers = rows.concat().iter().flat_map(|batch| {
            batch.column(1).as_primitive::<Int64Type>().values().to_vec()
        }).collect::<Vec<_>>();
        let every = i64::try_from(case.dataset.extent("row")).unwrap();
        prop_assert_eq!(numbers, (0..every).collect::<Vec<_>>());
    }

    /// The strips are the partitions, and nothing is moved or sorted but the result.
    #[test]
    fn dense_calls_have_a_list_for_every_row(
        case in generated(700, case),
        partitions in 1..5_usize,
        batch_size in 1..5_usize,
    ) {
        let engine = engine(partitions, batch_size);
        let mt = block_on(case.dense_mt(&engine));
        let count = annotate(Axis::Rows, "n", Named::aggregate("count", [], None));
        let action = count.call(&mt).unwrap().rows().collect();
        let mut frames = action.frames().into_iter();
        let entries = frames.find(|frame| {
            let FrameKind::Index(made) = frame.kind() else {
                return false;
            };
            made.outputs.iter().any(|output| output.lines.len() > 1)
        });
        let entries = Action::Collect(entries.unwrap().clone());
        let (lowered, plans) = block_on(async {
            let lowered = engine.lower(&entries).await.unwrap();
            let plans = engine.physical_plans(&lowered).await.unwrap();
            (lowered, plans)
        });
        let plan = DisplayableExecutionPlan::new(plans.last().unwrap().as_ref());
        let plan = plan.indent(false).to_string();
        for step in ["RepartitionExec", "HashJoinExec", "CoalescePartitions", "mode=Partial"] {
            prop_assert!(!plan.contains(step), "{}", plan);
        }
        prop_assert_eq!(plan.matches("SortExec").count(), 1, "{}", plan);
        let partitions = partitions.min(case.edges.len() + 1);
        let ranges = format!("RangesExec: {partitions} of strip");
        prop_assert_eq!(plan.matches(&ranges).count(), 5, "{}", plan);
        prop_assert_eq!(plan.matches("PackExec: strip, col").count(), 2, "{}", plan);
        // One for each branch. A join above the tiles would hold many strips at once.
        prop_assert_eq!(plan.matches("SortMergeJoinExec").count(), 2, "{}", plan);

        let batches = block_on(engine.run(&lowered)).unwrap();
        let found = denote(&batches, &lowered.layout).unwrap();
        let expected = case.dense("DP");
        let (rows, cols) = (case.dataset.extent("row"), case.dataset.extent("col"));
        let exists = entries.frames().last().unwrap().fields().last().unwrap().0.clone();
        for (name, of) in [
            ("DP", &(|cell: &(Value, bool)| cell.0.clone()) as &dyn Fn(&(Value, bool)) -> Value),
            (&exists, &|cell| if cell.1 { Value::Bool(true) } else { Value::NA }),
        ] {
            let ModelField::Values(found) = &found.fields[name] else {
                unreachable!("it has values")
            };
            let cells = (0..cols).flat_map(|col| (0..rows).map(move |row| (row, col)));
            let expected: Vec<_> = cells.map(|(row, col)| of(&expected[row][col])).collect();
            prop_assert_eq!(found, &expected);
        }
    }
}

/// A result has a value for every row and in every place.
#[test]
fn what_does_not_know_of_missing_places_cannot_read_them() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, calls, blocks) = dataset(choices).with_variants(choices);
    let case = Case::in_threes(dataset, calls, blocks);
    let engine = engine(2, 2);
    let stored = block_on(case.store(&engine)).unwrap();
    let calls = stored.frame("V").unwrap();
    let FrameKind::Read { source, .. } = calls.kind() else {
        unreachable!("it is stored")
    };
    let datasets = [source.clone()].into();
    let datasets = block_on(Datasets::open(&engine, &datasets)).unwrap();
    let frames = [stored_frame(&datasets, &calls)];
    let read = format!(
        "dims:
  row : key(rid)
  col : unkeyed
grids:
  row = (strip, r) by {path}@{version}.strips

V [strip, col] = read {path}@{version}.V {{DP[sparse r : row] fill NA, present[sparse r : row] = True fill False}}
",
        path = format!("`{}`", source.path),
        version = format!("`{}`", source.version),
    );
    for (rest, form) in [
        ("collect V", "reading lists that have only some places"),
        (
            "F [col] = { dp[c] <- mean(V.DP[strip, c][r])  fill nan }\ncollect F",
            "reading rows that can be missing",
        ),
    ] {
        let action = ScheduledAction::parse(&format!("{read}{rest}"), &frames).unwrap();
        let error = lower(&action, &datasets).unwrap_err();
        assert!(
            matches!(error, LowerError::NotBuilt { form: found, .. } if found == form),
            "{error}"
        );
    }
}

/// Lists of the rows of each strip next to those of the calls, in forms that `schedule` does not write. Each means
/// the same as the text without its strips.
#[test]
fn a_text_on_the_rows_of_each_strip_gives_what_it_means() {
    let config = ProptestConfig::with_cases(40);
    proptest!(config, |(case in generated(700, case))| texts_on_rows(&case));
}

fn texts_on_rows(case: &Case) {
    let engine = engine(2, 2);
    let stored = block_on(case.store(&engine)).unwrap();
    let frames = ["rows", "V"].map(|name| stored.frame(name).unwrap());
    let FrameKind::Read { source, .. } = frames[0].kind() else {
        unreachable!("it is stored")
    };
    let datasets = [source.clone()].into();
    let datasets = block_on(Datasets::open(&engine, &datasets)).unwrap();
    let frames = frames
        .each_ref()
        .map(|frame| stored_frame(&datasets, frame));
    let source = format!("`{}`@`{}`", source.path, source.version);
    let key = key(&case.dataset);
    let run = |rest: &str| {
        // A text has no dimension that nothing is over, and no frame that nothing reads.
        let (cols, calls) = match rest.contains("V.") {
            true => (
                "\n  col : unkeyed",
                format!("V [strip, col] = read {source}.V {{DP[sparse r : row] fill NA}}\n"),
            ),
            false => ("", String::new()),
        };
        let text = format!(
            "dims:
  row : {key}{cols}
grids:
  row = (strip, r) by {source}.strips

R [strip, r : row] = read {source}.rows {{rid, AF}}
R1 [strip][r : row] = R.{{rid, AF}}[strip, r]
{calls}{rest}"
        );
        let action = ScheduledAction::parse(&text, &frames);
        let action = action.unwrap_or_else(|error| panic!("{error}\n{text}"));
        let lowered = lower(&action, &datasets)?;
        let batches = block_on(engine.run(&lowered)).unwrap();
        let found = denote(&batches, &lowered.layout).unwrap();
        let read = |_: &SourceId, frame: &Name| match &**frame {
            "rows" => case.data("R"),
            frame => case.data(frame),
        };
        let expected = eval(&action.meaning().unwrap(), &read, OnError::Raise).unwrap();
        same(&expected, &found).unwrap_or_else(|error| panic!("{error}\n{text}"));
        Ok::<_, LowerError>(())
    };
    let works = [
        // What is reduced from the calls is added to the lists, and more is computed from those.
        "R2 = R1 + { n[strip][r] <- count()  where V.DP[strip, c][r] > 0 }
F [strip] = {
  n[strip][r : row] = R2.n[strip][r] + 1i64
  rid[strip][r : row] = R2.rid[strip][r]
}
F1 [row] = {
  n[(strip, r)] = F.n[strip][r]
  rid[(strip, r)] = F.rid[strip][r]
}
collect F1",
        // Out of the lists, but not out of the strips.
        "R2 [strip, r : row] = { AF[strip, r] = R1.AF[strip][r] }
R3 [strip][r : row] = R2.{AF}[strip, r]
F [row] = { AF[(strip, r)] = R3.AF[strip][r] }
collect F",
    ];
    for rest in works {
        run(rest).unwrap();
    }
    let not_built = "R2 [strip][r : row] = R.{AF}[strip, r] + { at[strip][r]: ->? r = r }
F [strip] = { AF[strip][r : row] = R1.AF[strip][R2.at[strip][r]] }
F1 [row] = { AF[(strip, r)] = F.AF[strip][r] }
collect F1";
    let error = run(not_built).unwrap_err();
    let form = "reading lists that number their places through an index field";
    assert!(
        matches!(error, LowerError::NotBuilt { form: found, .. } if found == form),
        "{error}"
    );
}

/// The plans of the dense calls of `docs/topics/walkthroughs.html#canary-2-standardize`, with an aggregate of
/// each row and a filter by it: the logical plan, and the physical one of two partitions.
#[test]
#[cfg_attr(feature = "vortex", ignore = "these plans read Parquet files")]
fn dense_calls_lower_to_these_plans() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, calls, blocks) = dataset(choices).with_variants(choices);
    let case = Case::in_threes(dataset, calls, blocks);
    let engine = engine(2, 2);
    let mt = block_on(case.dense_mt(&engine));
    let depth = Named::aggregate("mean", [field("DP")], None);
    let high = Expr::apply(">", [field("x"), field("AF")]);
    let methods = [annotate(Axis::Rows, "x", depth), keep(Axis::Rows, high)];
    let mt = methods
        .iter()
        .fold(mt, |mt, method| method.call(&mt).unwrap());
    let (lowered, plans) = block_on(async {
        let lowered = engine.lower(&mt.rows().collect()).await.unwrap();
        let plans = engine.physical_plans(&lowered).await.unwrap();
        (lowered, plans)
    });
    let physical = DisplayableExecutionPlan::new(plans.last().unwrap().as_ref());
    let logical = lowered.action.plan.display_indent();
    let found = format!("{logical}\n\n{}", physical.indent(false));
    assert_eq!(found, include_str!("plans/dense_calls.txt"), "{found}");
}

/// `to_dense_mt` and what follows it, from Hail 2 to a result, in one process or on workers that can be
/// lost.
#[test]
fn a_pipeline_on_dense_calls_gives_what_hail_2_defines() {
    let (ran, not_built, on_workers) = (Cell::new(0), Cell::new(0), Cell::new(0));
    let programs = generated(1000, |c| {
        let case = case(c);
        let methods = pipeline_on(c, Reference::dense(&case.dataset, &case.calls));
        (case, methods)
    });
    let config = ProptestConfig::with_cases(300);
    proptest!(config, |(
        (case, methods) in programs,
        partitions in 1..5_usize,
        batch_size in 1..5_usize,
        fates in prop::option::of(prop::collection::vec(prop::sample::select(FATES.to_vec()), 0..4)),
    )| {
        let memory = Arc::new(InMemory::new());
        let engine = engine_on(&memory, partitions, batch_size);
        let workers = Workers::new(&memory, fates.clone().unwrap_or_default());
        let engine = match fates {
            Some(_) => engine.with_workers(Arc::<Workers>::clone(&workers), SCRATCH).unwrap(),
            None => engine,
        };
        let mt = block_on(case.dense_mt(&engine));
        let tables = block_on(store_tables(&engine, &case.dataset, 1)).unwrap();
        let call = |mt: MatrixTable, method: &Method| method.in_tables(&tables).call(&mt).unwrap();
        let mt = methods.iter().fold(mt, call);
        let reference = Reference::dense(&case.dataset, &case.calls);
        let reference = methods.iter().fold(reference, |on, method| on.call(method));
        for (axis, table) in [(Axis::Rows, mt.rows()), (Axis::Cols, mt.cols().unwrap())] {
            let action = table.collect();
            block_on(prints_its_stored_plans(&engine, &action)).map_err(TestCaseError::fail)?;
            let output = match block_on(engine.collect(&action)) {
                Err(EngineError::Plan(
                    PlanError::Schedule(ScheduleError::NotBuilt { .. })
                    | PlanError::Lower(LowerError::NotBuilt { .. }),
                )) => {
                    not_built.set(not_built.get() + 1);
                    continue;
                }
                output => output.map_err(|error| error.to_string()),
            };
            let found = output.and_then(|output| denote(&output.batches, &output.layout));
            let checked = found.and_then(|found| same(&reference.table(axis), &found));
            prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
            ran.set(ran.get() + 1);
        }
        prop_assert_eq!(left_in(&memory, "100% scratch"), 0);
        on_workers.set(on_workers.get() + usize::from(!workers.tasks().is_empty()));
    });
    let (ran, not_built, on_workers) = (ran.get(), not_built.get(), on_workers.get());
    assert!(
        ran > 9 * not_built && on_workers > 50,
        "{ran} ran, {on_workers} on workers, and {not_built} did not"
    );
}
