//! A small VDS that is written and read strip by strip, and dense calls made from it by a plan that is
//! written by hand.

use std::collections::HashMap;
use std::sync::Arc;

use arrow::array::{Array, AsArray, Int32Array, RecordBatch, UInt64Array};
use arrow::compute::take_record_batch;
use arrow::datatypes::{Int32Type, Int64Type};
use datafusion::datasource::provider_as_source;
use datafusion::functions_aggregate::expr_fn::{array_agg, min};
use datafusion::logical_expr::{
    Expr as DfExpr, ExprFunctionExt, JoinType, LogicalPlan, LogicalPlanBuilder, lit,
};
use datafusion::physical_plan::display::DisplayableExecutionPlan;
use datafusion::physical_plan::{ExecutionPlanProperties, collect_partitioned};
use hail_core::aggregators::tile_of_first;
use hail_core::frames::{Frame, SourceId};
use hail_core::functions::lists::{searchsorted, shared};
use hail_core::hail2::{COVERED, PRESENT};
use hail_core::layout::{Coord, Layout, Rows, Stored, StoredField};
use hail_core::model::{ModelField, ModelFrame};
use hail_core::testing::frames::{Dataset, dataset};
use hail_core::testing::stored::{denote_sparse, materialize_sparse};
use hail_core::testing::{Choices, generated};
use hail_core::types::{HailType, Name, Value, from_arrow};
use proptest::prelude::*;

use super::stored::{PATH, block_on, engine, fields, new_dataset};
use crate::df_ext::{OrderedUnion, TILE_OF_FIRST, aggregate_udf};
use crate::engine::Engine;
use crate::lower::Step;
use crate::primitives::{column, int, length};
use crate::storage::{NewDataset, NewSparse, NewStrips, StorageError, StoredDataset};

/// A dataset with calls and reference data, and how to store it.
#[derive(Clone, Debug)]
struct Case {
    dataset: Dataset,
    calls: Frame,
    blocks: Frame,
    /// The first locus of each strip but the first.
    edges: Vec<i32>,
    /// The first strip of each partition but the first.
    cuts: Vec<usize>,
    /// The places to cut runs at, and to move the stored rows by.
    seeds: Vec<usize>,
}

fn case(choices: &mut Choices) -> Case {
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
    fn data(&self, name: &str) -> ModelFrame {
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

    async fn store(&self, engine: &Engine) -> Result<StoredDataset, StorageError> {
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
            let found = block_on(engine.frame(&step).collect_partitioned()).unwrap();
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
            let found = denote_sparse(&found.concat(), &layout, &expected.extents);
            prop_assert_eq!(found, Ok(expected));
        }
        let rows = stored.in_strips(&"row".into(), &case.cuts).unwrap().1;
        let plan = LogicalPlanBuilder::scan("t", provider_as_source(rows), None);
        let step = Step { plan: plan.unwrap().build().unwrap(), width: 1 };
        let rows = block_on(engine.frame(&step).collect_partitioned()).unwrap();
        let numbers = rows.concat().iter().flat_map(|batch| {
            batch.column(1).as_primitive::<Int64Type>().values().to_vec()
        }).collect::<Vec<_>>();
        let every = i64::try_from(case.dataset.extent("row")).unwrap();
        prop_assert_eq!(numbers, (0..every).collect::<Vec<_>>());
    }

    /// The plan of the walkthrough, but for the fields: a row for each strip, with a tile of each field.
    #[test]
    fn dense_calls_come_from_a_plan_of_these_parts(
        case in generated(700, case),
        batch_size in 1..5_usize,
    ) {
        let engine = engine(3, batch_size);
        let cols = case.dataset.extent("col");
        let stored = block_on(case.store(&engine)).unwrap();
        let locus = case.new_dataset().keys["row"][0].clone();
        let frame = engine.frame(&Step {
            plan: dense_calls(&stored, &case.cuts, &locus, cols),
            width: 1,
        });
        let context = Arc::new(frame.task_ctx());
        let (plan, found) = block_on(async {
            let plan = frame.create_physical_plan().await.unwrap();
            let found = collect_partitioned(Arc::clone(&plan), context).await.unwrap();
            (plan, found)
        });
        // The strips are the partitions, and nothing is moved or sorted.
        let shown = DisplayableExecutionPlan::new(plan.as_ref()).indent(false).to_string();
        prop_assert_eq!(plan.output_partitioning().partition_count(), case.cuts.len() + 1);
        for step in ["RepartitionExec", "SortExec", "HashJoinExec", "CoalescePartitions"] {
            prop_assert!(!shown.contains(step), "{}", shown);
        }
        prop_assert!(!shown.contains("mode=Partial"), "{}", shown);

        let list = |ty| HailType::array(HailType::array(ty));
        let mut rows: Vec<Vec<(Value, bool)>> = Vec::new();
        for batch in found.iter().flatten() {
            let counts = batch.column(1).as_primitive::<Int64Type>().values();
            let tiles = from_arrow(&list(HailType::Int32), batch.column(2));
            let exist = from_arrow(&list(HailType::Bool), batch.column(3));
            for ((count, tile), exists) in counts.iter().zip(tiles).zip(exist) {
                let count = usize::try_from(*count).unwrap();
                // A strip with no call and no block.
                let empty = || Value::Array(vec![Value::Array(vec![Value::NA; cols]); count]);
                let [tile, exists] = [tile, exists].map(|tile| match tile {
                    Value::NA => empty(),
                    tile => tile,
                });
                let (Value::Array(tile), Value::Array(exists)) = (tile, exists) else {
                    unreachable!("they are lists")
                };
                prop_assert_eq!(tile.len(), count);
                for (values, exists) in tile.into_iter().zip(exists) {
                    let (Value::Array(values), Value::Array(exists)) = (values, exists) else {
                        unreachable!("they are lists of lists")
                    };
                    let exists = exists.into_iter().map(|exists| exists == Value::Bool(true));
                    rows.push(values.into_iter().zip(exists).collect());
                }
            }
        }
        prop_assert_eq!(rows, case.dense("DP"));
    }
}

/// ```text
/// S = γ[strip; first = min(row), loci = shared(array_agg(locus ORDER BY row))](R)
/// A = π[strip, from = row - first, to = from + 1, …](V ⋈[strip] S)
/// B = π[strip, from, to = searchsorted(loci, lo | hi), …](Ref ⋈[strip] S)
/// T = S ⟕[strip] γ[strip; tile(first)(…, DP), tile(first)(…, true)](OrderedUnion[strip](A, B))
/// ```
fn dense_calls(stored: &StoredDataset, cuts: &[usize], locus: &Name, cols: usize) -> LogicalPlan {
    let scan = |name: &str| {
        let table = stored.in_strips(&name.into(), cuts).unwrap().1;
        LogicalPlanBuilder::scan(name, provider_as_source(table), None).unwrap()
    };
    let sites = || {
        let by_row = vec![column("row").sort(true, false)];
        let loci = array_agg(column(locus)).order_by(by_row).build().unwrap();
        let element = HailType::Int32.arrow();
        scan("row")
            .aggregate(
                [column("strip")],
                [min(column("row")).alias("first"), loci.alias("loci")],
            )
            .unwrap()
            .project([
                column("strip").alias("of"),
                column("first"),
                shared(column("loci"), &element).alias("loci"),
                length(column("loci")).alias("rows"),
            ])
            .unwrap()
            .build()
            .unwrap()
    };
    let branch = |name: &str, from: DfExpr, to: DfExpr| {
        let on = (vec!["strip"], vec!["of"]);
        let ends = [from.alias("from"), to.alias("to")];
        let others = ["strip", "rows", "col", "DP"].map(column);
        let joined = scan(name).join(sites(), JoinType::Inner, on, None).unwrap();
        let rows = joined.project(others.into_iter().chain(ends)).unwrap();
        rows.build().unwrap()
    };
    let place = |end: &str| searchsorted(vec![column("loci")], vec![column(end)]);
    let from = || column("row") - column("first");
    let calls = branch("V", from(), from() + int(1));
    let blocks = branch("B", place("genome lo"), place("genome hi"));
    let union = OrderedUnion::try_new(vec![calls, blocks], vec!["strip".into()]).unwrap();
    let tile = |ty: &HailType, value: DfExpr| {
        let places = [
            column("from"),
            column("to"),
            column("rows"),
            column("col"),
            int(cols),
        ];
        let tile = aggregate_udf(TILE_OF_FIRST.into(), tile_of_first(ty).unwrap(), false);
        tile.call(places.into_iter().chain([value]).collect())
    };
    let tiles = LogicalPlanBuilder::from(union.into_plan())
        .aggregate(
            [column("strip")],
            [
                tile(&HailType::Int32, column("DP")).alias("DP"),
                tile(&HailType::Bool, lit(true)).alias("exists"),
            ],
        )
        .unwrap()
        .build()
        .unwrap();
    let on = (vec!["of"], vec!["strip"]);
    LogicalPlanBuilder::from(sites())
        .join(tiles, JoinType::Left, on, None)
        .unwrap()
        .project(["of", "rows", "DP", "exists"].map(column))
        .unwrap()
        .build()
        .unwrap()
}
