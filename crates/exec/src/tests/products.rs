//! A product that is computed in boxes, from tiles that were stored, is the one that the model gives.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;

use arrow::array::RecordBatch;
use datafusion::object_store::memory::InMemory;
use datafusion::physical_plan::{ExecutionPlanProperties, displayable};
use futures::{FutureExt, StreamExt};
use hail_core::expr::Expr;
use hail_core::frames::{Scheduled, ScheduledAction, ScheduledStatement, Tiles};
use hail_core::hail2::MatrixTable;
use hail_core::layout::Layout;
use hail_core::model::{ModelField, ModelFrame};
use hail_core::schedule::ScheduleError;
use hail_core::testing::Choices;
use hail_core::testing::frames::{Dataset, dataset, same, term, weighted};
use hail_core::testing::generated;
use hail_core::testing::hail2::{Method, Reference, pipeline};
use hail_core::testing::scheduled::{output, read_at, statement};
use hail_core::types::{HailType, Name, Value, from_arrow};
use proptest::prelude::*;

use super::distributed::{FATES, Fate, SCRATCH, Workers, left_in};
use super::source::{Memory, five_by_four, in_threes};
use super::stored::{block_on, engine_on, matrix_table, store, store_tables};
use super::tiles::rows;
use crate::engine::{EngineError, Output, PlanError};
use crate::lower::{LowerError, lower};

/// The matrix that some tiles are of. The first two columns say which each is, and are in order.
fn put_together(batches: &[RecordBatch], layout: &Layout) -> Result<ModelFrame, String> {
    let ([_, _], [first, ..]) = (&layout.top[..], &layout.fields[..]) else {
        return Err(format!("not in blocks: {layout:?}"));
    };
    let roles = [0, 1].map(|i| first.nested[i].0.clone());
    let column = |ty: &HailType, i: usize| -> Vec<Value> {
        let batches = batches.iter();
        let values = batches.flat_map(|batch| from_arrow(ty, batch.column(i)));
        values.collect()
    };
    let numbers = |i| -> Vec<usize> {
        let numbers = column(&HailType::Int64, i).into_iter();
        let number = |value| match value {
            Value::Int64(number) => usize::try_from(number).unwrap(),
            other => panic!("{other} is not a number"),
        };
        numbers.map(number).collect()
    };
    let places: Vec<_> = numbers(0).into_iter().zip(numbers(1)).collect();
    let blocks = places.last().map_or([0, 0], |(i, j)| [i + 1, j + 1]);
    let every = (0..blocks[0]).flat_map(|i| (0..blocks[1]).map(move |j| (i, j)));
    if !every.eq(places.iter().copied()) {
        return Err(format!("the tiles are {places:?}"));
    }
    let list = |value: &Value| match value {
        Value::Array(elements) => elements.clone(),
        other => panic!("{other} is not a list"),
    };
    let mut extents = BTreeMap::new();
    let mut fields = BTreeMap::new();
    for (i, field) in layout.fields.iter().enumerate() {
        let ty = HailType::array(HailType::array(field.value.clone()));
        let tiles: Vec<Vec<Value>> = column(&ty, 2 + i).iter().map(list).collect();
        // The rows of the matrix, each from the tiles beside each other.
        let mut matrix: Vec<Vec<Value>> = Vec::new();
        for beside in tiles.chunks(blocks[1].max(1)) {
            let from = matrix.len();
            matrix.resize(from + beside[0].len(), vec![]);
            for tile in beside {
                if tile.len() != matrix.len() - from {
                    return Err("tiles beside each other differ in height".into());
                }
                let rows = matrix[from..].iter_mut().zip(tile);
                rows.for_each(|(row, part)| row.extend(list(part)));
            }
        }
        let width = matrix.first().map_or(0, Vec::len);
        if matrix.iter().any(|row| row.len() != width) {
            return Err("tiles above each other differ in width".into());
        }
        extents = [(roles[0].clone(), matrix.len()), (roles[1].clone(), width)].into();
        if roles[0] > roles[1] {
            matrix = (0..width)
                .map(|col| matrix.iter().map(|row| row[col].clone()).collect())
                .collect();
        }
        fields.insert(field.name.clone(), ModelField::Values(matrix.concat()));
    }
    Ok(ModelFrame { extents, fields })
}

const NO_ROWS: &str = "there are no rows to multiply";

fn sizes(c: &mut Choices) -> ([usize; 2], [usize; 3]) {
    let tile = [1 + c.below(4), 1 + c.below(3)];
    (tile, [1 + c.below(3), 1 + c.below(3), 1 + c.below(3)])
}

#[test]
fn a_matrix_in_blocks_is_what_hail_2_defines() {
    let (ran, no_rows, not_built) = (Cell::new(0), Cell::new(0), Cell::new(0));
    let (merged, tiled) = (Cell::new(0), Cell::new(0));
    let programs = generated(700, |c| {
        let dataset = dataset(c);
        let methods = pipeline(c, &dataset);
        let fates: Vec<Fate> = (0..c.below(4)).map(|_| *c.pick(&FATES)).collect();
        (dataset, methods, sizes(c), fates)
    });
    let config = ProptestConfig::with_cases(300);
    proptest!(config, |(
        (dataset, methods, (tile, product_box), fates) in programs,
        files in 1..4_usize,
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
    )| {
        let reference = methods.iter().fold(Reference::new(&dataset), |on, method| on.call(method));
        let Some((call, expected)) = reference.relatedness() else {
            return Ok(());
        };
        let memory = Arc::new(InMemory::new());
        let engine = |_: usize| {
            let engine = engine_on(&memory, partitions, batch_size).with_max_held(0);
            engine.with_tile(tile).with_product_box(product_box)
        };
        let alone = engine(0).with_scratch(SCRATCH).unwrap();
        let workers = Workers::new(&memory, fates);
        let on_workers = engine(1).with_workers(Arc::<Workers>::clone(&workers), SCRATCH).unwrap();
        let stored = block_on(store(&alone, &dataset, files)).unwrap();
        let tables = block_on(store_tables(&alone, &dataset, files)).unwrap();
        let on = |mt: MatrixTable, method: &Method| method.in_tables(&tables).call(&mt).unwrap();
        let mt = methods.iter().fold(matrix_table(&stored), on);
        let call = mt.field(&call).unwrap();
        let action = mt.genetic_relatedness_matrix(&call).unwrap().collect();
        let ModelField::Values(cells) = &expected.fields["x"] else {
            panic!("the cells are values")
        };
        // Nothing over nothing.
        let is_nan = |cell: &Value| matches!(cell, Value::Float64(cell) if cell.is_nan());
        let is_empty = cells.iter().all(is_nan);
        for engine in [&alone, &on_workers] {
            let found = block_on(engine.collect(&action));
            prop_assert_eq!(left_in(&memory, "100% scratch"), 0);
            let Output { batches, layout } = match found {
                Ok(output) => output,
                Err(EngineError::Plan(
                    PlanError::Schedule(ScheduleError::NotBuilt { .. })
                    | PlanError::Lower(LowerError::NotBuilt { .. }),
                )) => {
                    not_built.set(not_built.get() + 1);
                    continue;
                }
                Err(error) => {
                    // Every row was dropped, or every column.
                    let error = error.to_string();
                    prop_assert!(is_empty && error.contains(NO_ROWS), "{error}\n{action}");
                    no_rows.set(no_rows.get() + 1);
                    continue;
                }
            };
            // Without stored columns the product is small.
            if layout.top.is_empty() {
                continue;
            }
            let checked = put_together(&batches, &layout).and_then(|found| same(&expected, &found));
            prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
            ran.set(ran.get() + 1);
            let tiles: usize = batches.iter().map(RecordBatch::num_rows).sum();
            tiled.set(tiled.get() + usize::from(tiles > 1));
            merged.set(merged.get() + usize::from(product_box != [3, 3, 3]));
        }
    });
    let (ran, no_rows, not_built) = (ran.get(), no_rows.get(), not_built.get());
    assert!(
        ran > 100 && ran > 3 * not_built,
        "{ran} ran, {no_rows} had no rows, and {not_built} did not"
    );
    assert!(no_rows > 10, "{no_rows} of {ran} have no rows");
    let (merged, tiled) = (merged.get(), tiled.get());
    assert!(
        tiled > ran / 2 && merged > ran / 2,
        "{tiled} and {merged} of {ran}"
    );
}

const TILE: [(&str, &str); 4] = [("st", "st"), ("cb", "cb"), ("row", "r"), ("col", "c")];
const OTHER: [(&str, &str); 4] = [("st", "st"), ("cb", "cb2"), ("row", "r"), ("col", "c2")];

/// The entries of a dataset as tiles of this size.
fn entry_tiles(dataset: &Dataset, [height, width]: [usize; 2]) -> Scheduled {
    let tiles = Tiles {
        of: rows(dataset, None),
        fields: vec!["y".into(), "DP".into()],
        rows: height,
        cols: width,
    };
    Scheduled::tiles(tiles, ["st", "cb"]).unwrap()
}

fn or_zero(input: &str) -> Expr {
    let zero = Expr::Literal(HailType::Float64, Value::Float64(0.0));
    Expr::apply("coalesce", [Expr::field(input, "y"), zero])
}

/// `K.x[cb, cb2][c, c2] += dot(coalesce(G.y[st, cb][r, c], 0), H.y[st, cb2][r, c2]) over st, r`, and `n`,
/// the same with the number of rows as a factor.
fn dots(dataset: &Dataset, tiles: &Scheduled) -> ScheduledStatement<Expr> {
    let nested = [("a", "c"), ("b", "c2")];
    let total = Expr::apply("to_float64", [Expr::field("N", "n")]);
    let scaled = Expr::apply("*", [or_zero("H"), total]);
    let count = {
        let count = output("n", [], Some("count"), term([]));
        let inputs = vec![read_at("F", &rows(dataset, None), [("row", "r")])];
        let count = statement(None, ["r"], inputs, [], vec![count]);
        Scheduled::statement(count).unwrap().materialize()
    };
    statement(
        None,
        ["st", "r", "cb", "c", "cb2", "c2"],
        vec![
            read_at("G", tiles, TILE),
            read_at("H", tiles, OTHER),
            read_at("N", &count, []),
        ],
        [("cb", "cb"), ("cb2", "cb2")],
        vec![
            output(
                "x",
                nested,
                Some("dot"),
                term([or_zero("G"), Expr::field("H", "y")]),
            ),
            output("n", nested, Some("dot"), term([or_zero("G"), scaled])),
        ],
    )
}

fn boxes([one, other, strips]: [usize; 3]) -> [(Name, usize); 3] {
    [("cb", one), ("cb2", other), ("st", strips)].map(|(var, size)| (var.into(), size))
}

/// A statement with expressions over the tiles, and several outputs.
#[test]
fn a_statement_in_boxes_gives_what_it_means() {
    let ran = Cell::new(0);
    let cases = generated(500, |c| {
        let dataset = dataset(c);
        (dataset, sizes(c))
    });
    proptest!(ProptestConfig::with_cases(200), |(
        (dataset, (tile, product_box)) in cases,
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
    )| {
        if dataset.extent("row") * dataset.extent("col") == 0 {
            return Ok(());
        }
        let memory = Memory { dataset: &dataset, partitions, batch_size };
        let dots = dots(&dataset, &entry_tiles(&dataset, tile));
        let product = Scheduled::statement(dots).unwrap();
        let action = ScheduledAction::Collect(product.in_boxes(&boxes(product_box)).unwrap());
        let lowered = lower(&action, &memory).unwrap();
        let batches = block_on(memory.engine().run(&lowered)).unwrap();
        let found = put_together(&batches, &lowered.layout);
        let checked = found.and_then(|found| same(&memory.expected(&action), &found));
        prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
        ran.set(ran.get() + 1);
    });
    assert!(ran.get() > 100, "{} ran", ran.get());
}

/// Each box is a partition of the scan, whose rows go to an aggregate one product at a time. The only
/// exchange is of its results. What is not computed is read where it is, so the two arguments are one column where
/// both blocks are the same, and `dot` computes half of it.
#[test]
fn a_product_in_boxes_is_an_aggregate_over_pairs_of_tiles() {
    let dataset = five_by_four();
    let memory = in_threes(&dataset);
    let mut product = dots(&dataset, &entry_tiles(&dataset, [2, 3]));
    product.outputs.truncate(1);
    product.outputs[0].body = term([Expr::field("G", "y"), Expr::field("H", "y")]).into();
    let product = Scheduled::statement(product).unwrap();
    let action = ScheduledAction::Collect(product.in_boxes(&boxes([1, 2, 2])).unwrap());
    let lowered = lower(&action, &memory).unwrap();
    let engine = memory.engine();
    let plans = block_on(engine.physical_plans(&lowered)).unwrap();
    let plan = displayable(plans.last().unwrap().as_ref())
        .indent(false)
        .to_string();
    // The partitions have 2, 2 and 1 rows, so a strip each, and there are two blocks of columns.
    let expected = "\
SortPreservingMergeExec: [cb@0 ASC NULLS LAST, cb2@1 ASC NULLS LAST]
  SortExec: expr=[cb@0 ASC NULLS LAST, cb2@1 ASC NULLS LAST], preserve_partitioning=[true]
    AggregateExec: mode=FinalPartitioned, gby=[cb@0 as cb, cb2@1 as cb2], aggr=[over(tile(dot))(pairs.G y, pairs.H y) as x]
      RepartitionExec: partitioning=Hash([cb@0, cb2@1], 3), input_partitions=4
        AggregateExec: mode=Partial, gby=[cb@0 as cb, cb2@1 as cb2], aggr=[over(tile(dot))(pairs.G y, pairs.H y) as x]
          ProjectionExec: expr=[cb@1 as cb, cb2@2 as cb2, G y@3 as G y, H y@5 as H y]
            ReadPairsExec: 12 pairs of tiles, in 4 boxes of 1 by 2 by 2
";
    assert_eq!(plan, expected);
}

/// A box has the threads and the memory of a process to itself, also if the plan runs in one. It lets go when
/// it ends, here with an error: the tiles were deleted once the plans were made.
#[test]
fn one_box_runs_at_a_time() {
    let dataset = five_by_four();
    let engine = engine_on(&Arc::new(InMemory::new()), 3, 2);
    let product = Scheduled::statement(dots(&dataset, &entry_tiles(&dataset, [2, 3]))).unwrap();
    let action = ScheduledAction::Collect(product.in_boxes(&boxes([1, 1, 9])).unwrap());
    let lowered = lower(&action, &in_threes(&dataset)).unwrap();
    let plans = block_on(engine.physical_plans(&lowered)).unwrap();
    let mut pairs = Arc::clone(plans.last().unwrap());
    while pairs.name() != "ReadPairsExec" {
        let below = Arc::clone(pairs.children()[0]);
        pairs = below;
    }
    assert_eq!(pairs.output_partitioning().partition_count(), 4);
    let context = Arc::new(engine.frame(&lowered.action, None).task_ctx());
    block_on(async {
        let start = |i| pairs.execute(i, Arc::clone(&context)).unwrap();
        let (mut first, mut second) = (start(0), start(1));
        assert!(first.next().now_or_never().is_none());
        for _ in 0..20 {
            tokio::task::yield_now().await;
            assert!(second.next().now_or_never().is_none());
        }
        assert!(first.next().await.unwrap().is_err());
        assert!(second.next().await.unwrap().is_err());
    });
}

#[test]
fn a_form_of_boxes_that_is_not_built_is_an_error_that_names_it() {
    let dataset = five_by_four();
    let memory = in_threes(&dataset);
    let tiles = entry_tiles(&dataset, [2, 3]);
    let error = |change: &dyn Fn(&mut ScheduledStatement<Expr>)| {
        let mut dots = dots(&dataset, &tiles);
        change(&mut dots);
        let product = Scheduled::statement(dots).unwrap();
        let action = ScheduledAction::Collect(product.in_boxes(&boxes([1, 1, 1])).unwrap());
        lower(&action, &memory).unwrap_err().to_string()
    };
    let both = |body| {
        move |dots: &mut ScheduledStatement<Expr>| {
            dots.outputs[0].body = hail_core::frames::Body::clone(&body).into();
        }
    };
    let sum = Expr::apply("+", [or_zero("G"), or_zero("H")]);
    let along_both = error(&both(term([sum, or_zero("H")])));
    let not_each = "a dot whose arguments are not each computed from a tile is not built yet";
    assert!(along_both.contains(not_each), "{along_both}");
    let half = Expr::Literal(HailType::Float64, Value::Float64(0.5));
    let with_weight = error(&both(weighted([or_zero("G"), or_zero("H")], half)));
    assert!(with_weight.contains(not_each), "{with_weight}");
    let of_sum = error(&|dots| {
        dots.outputs[0].aggregator = Some("sum".into());
        dots.outputs[0].body = term([or_zero("G")]).into();
    });
    assert!(
        of_sum.contains("boxes of an aggregate that is not a dot is not built yet"),
        "{of_sum}"
    );
    // Tiles that nothing is multiplied with have no table of pairs.
    let without = Scheduled::statement(dots(&dataset, &tiles)).unwrap();
    let without = lower(&ScheduledAction::Collect(without), &memory).unwrap_err();
    assert!(
        without.to_string().contains("is not built yet"),
        "{without}"
    );
}
