//! A product that is computed in boxes, from tiles that were stored, is the one that the model gives.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use arrow::array::{AsArray, RecordBatch};
use arrow::compute::filter_record_batch;
use arrow::datatypes::Int64Type;
use datafusion::common::{DFSchema, ScalarValue};
use datafusion::logical_expr::{
    Expr as DfExpr, LogicalPlan, LogicalPlanBuilder, Operator, binary_expr, col, lit,
};
use datafusion::object_store::memory::InMemory;
use datafusion::physical_plan::{ExecutionPlanProperties, displayable};
use futures::{FutureExt, StreamExt};
use hail_core::expr::Expr;
use hail_core::frames::{
    Scheduled, ScheduledAction, ScheduledBody, ScheduledInput, ScheduledStatement, Tiles,
};
use hail_core::hail2::MatrixTable;
use hail_core::layout::Layout;
use hail_core::model::{ModelField, ModelFrame};
use hail_core::schedule::ScheduleError;
use hail_core::testing::Choices;
use hail_core::testing::frames::{Dataset, dataset, same, term, weighted};
use hail_core::testing::generated;
use hail_core::testing::hail2::{Method, Reference, pipeline};
use hail_core::testing::scheduled::{of_needed, output, read_at, statement};
use hail_core::types::{HailType, Name, Value, from_arrow};
use proptest::prelude::*;

use super::distributed::{FATES, Fate, SCRATCH, Workers, left_in};
use super::source::{Memory, five_by_four, in_threes, prints_its_stored_plans};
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
    Ok(ModelFrame {
        extents,
        ragged: vec![],
        fields,
    })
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
            block_on(prints_its_stored_plans(engine, &action)).map_err(TestCaseError::fail)?;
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
        ran > 60 && ran > 3 * not_built,
        "{ran} ran, {no_rows} had no rows, and {not_built} did not"
    );
    assert!(no_rows > 10, "{no_rows} of {ran} have no rows");
    let (merged, tiled) = (merged.get(), tiled.get());
    assert!(
        tiled > ran / 3 && merged > ran / 2,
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

const ORDERS: [&str; 4] = ["<=", "<", ">=", ">"];

/// `i[cb] <= i[cb2]`, or another order, as inputs that have the numbers and an expression.
fn in_order(tiles: &Scheduled, order: &str) -> ([ScheduledInput; 2], Expr) {
    let grid = tiles.fields()[0].nested[1].1.grid();
    let numbers = Scheduled::blocks(grid.unwrap()).unwrap();
    let inputs = [("A", "cb"), ("B", "cb2")].map(|(name, var)| {
        let role = numbers.top()[0].role.clone();
        read_at(name, &numbers, [(&*role, var)])
    });
    let args = ["A", "B"].map(|input| Expr::field(input, "i"));
    (inputs, Expr::apply(order, args))
}

/// The same dots, only where the blocks are in some order.
fn half_of(
    dots: &ScheduledStatement<Expr>,
    tiles: &Scheduled,
    order: &str,
) -> ScheduledStatement<Expr> {
    let (numbers, weight) = in_order(tiles, order);
    let mut half = dots.clone();
    half.inputs.extend(numbers);
    for output in &mut half.outputs {
        let ScheduledBody::Term(term) = &mut output.body else {
            unreachable!("a dot has one term")
        };
        term.weight = Some(weight.clone());
    }
    half
}

/// `if i[cb] <= i[cb2] then P.x[cb, cb2][c, c2] else P.x[cb2, cb][c2, c]`, or for another order.
fn whole_of(half: &Scheduled, tiles: &Scheduled, order: &str) -> ScheduledStatement<Expr> {
    let (numbers, condition) = in_order(tiles, order);
    let there = [("cb", "cb"), ("cb2", "cb2"), ("a", "c"), ("b", "c2")];
    let mirrored = [("cb", "cb2"), ("cb2", "cb"), ("a", "c2"), ("b", "c")];
    let mut inputs = vec![read_at("P", half, there), read_at("Q", half, mirrored)];
    inputs.extend(numbers);
    let outputs = half.fields().iter().map(|field| {
        let [there, mirrored] = ["P", "Q"].map(|input| Expr::field(input, &field.name));
        let value = Expr::if_else(condition.clone(), there, mirrored);
        output(&field.name, [("a", "c"), ("b", "c2")], None, term([value]))
    });
    let blocks = [("cb", "cb"), ("cb2", "cb2")];
    let vars = ["cb", "cb2", "c", "c2"];
    statement(None, vars, inputs, blocks, outputs.collect())
}

/// Each half of a matrix is read from the other, whether that is there or not. If it needs what is missing, it
/// is an error.
#[test]
fn a_half_is_read_at_both_of_its_places() {
    let (ran, missing) = (Cell::new(0), Cell::new(0));
    let cases = generated(500, |c| {
        let dataset = dataset(c);
        let of = [*c.pick(&ORDERS), *c.pick(&ORDERS)];
        (dataset, sizes(c), of, c.below(4) > 0)
    });
    proptest!(ProptestConfig::with_cases(300), |(
        (dataset, (tile, product_box), [there, read], leaves_out) in cases,
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
    )| {
        if dataset.extent("row") * dataset.extent("col") == 0 {
            return Ok(());
        }
        let memory = Memory { dataset: &dataset, partitions, batch_size };
        let tiles = entry_tiles(&dataset, tile);
        let dots = dots(&dataset, &tiles);
        let dots = if leaves_out { half_of(&dots, &tiles, there) } else { dots };
        let half = Scheduled::statement(dots).unwrap();
        let mut half = half.in_boxes(&boxes(product_box)).unwrap();
        if leaves_out {
            half = half.leave_out().unwrap();
        }
        let whole = Scheduled::statement(whole_of(&half, &tiles, read)).unwrap();
        let action = ScheduledAction::Collect(whole);
        // `there` has the blocks on the diagonal, or `read` does not ask for them.
        let same_side = there[..1] == read[..1];
        let is_there = !leaves_out || same_side && there.len() == 2;
        let lowered = match lower(&action, &memory) {
            Ok(lowered) => lowered,
            Err(error) => {
                let error = error.to_string();
                prop_assert!(error.contains("reading rows that can be missing"), "{error}");
                prop_assert!(!is_there, "{action}");
                missing.set(missing.get() + 1);
                return Ok(());
            }
        };
        prop_assert!(is_there, "{action}");
        memory.prints_its_plans(&action).map_err(TestCaseError::fail)?;
        let batches = block_on(memory.engine().run(&lowered)).unwrap();
        let found = put_together(&batches, &lowered.layout);
        let expected = memory.expected_in_tiles(&action, tile);
        let checked = found.and_then(|found| same(&expected, &found));
        prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
        ran.set(ran.get() + 1);
    });
    let (ran, missing) = (ran.get(), missing.get());
    assert!(ran > 60 && missing > 60, "{ran} ran, {missing} did not");
}

/// The weight is a filter of the pairs, so tiles that nothing is multiplied with are not loaded. What is read
/// from half of the result is one operator above the aggregate, which runs once.
#[test]
fn half_of_a_product_is_computed_once() {
    let dataset = five_by_four();
    let memory = in_threes(&dataset);
    let tiles = entry_tiles(&dataset, [2, 1]);
    let mut product = dots(&dataset, &tiles);
    product.outputs.truncate(1);
    product.outputs[0].body = term([Expr::field("G", "y"), Expr::field("H", "y")]).into();
    let half = of_needed(half_of(&product, &tiles, "<=")).unwrap();
    let half = half
        .in_boxes(&boxes([2, 2, 9]))
        .unwrap()
        .leave_out()
        .unwrap();
    let whole = Scheduled::statement(whole_of(&half, &tiles, "<=")).unwrap();
    let lowered = lower(&ScheduledAction::Collect(whole), &memory).unwrap();
    let plans = block_on(memory.engine().physical_plans(&lowered)).unwrap();
    let plan = displayable(plans.last().unwrap().as_ref())
        .indent(false)
        .to_string();
    // Of 16 pairs of blocks 10 are in order, in three strips. One of the four boxes has none.
    let expected = "\
SortPreservingMergeExec: [cb@0 ASC NULLS LAST, cb2@1 ASC NULLS LAST]
  SortExec: expr=[cb@0 ASC NULLS LAST, cb2@1 ASC NULLS LAST], preserve_partitioning=[true]
    ExpandExec: [cb@0, cb2@1, x@2] where cb2@1 >= cb@0; [cb2@1, cb@0, transposed(x@2)] where cb2@1 > cb@0
      AggregateExec: mode=FinalPartitioned, gby=[cb@0 as cb, cb2@1 as cb2], aggr=[over(tile(dot))(pairs.0 y, pairs.1 y) as x]
        RepartitionExec: partitioning=Hash([cb@0, cb2@1], 3), input_partitions=3
          AggregateExec: mode=Partial, gby=[0 cb@0 as cb, 1 cb@1 as cb2], aggr=[over(tile(dot))(pairs.0 y, pairs.1 y) as x]
            ProjectionExec: expr=[0 cb@1 as 0 cb, 1 cb@2 as 1 cb, 0 y@3 as 0 y, 1 y@5 as 1 y]
              ReadPairsExec: 30 pairs of tiles, in 3 boxes of 2 by 2 by 9
";
    assert_eq!(plan, expected);
}

/// What says which pairs are needed: comparisons of the strip, the two blocks and constants.
fn of_places(c: &mut Choices, places: &[DfExpr]) -> DfExpr {
    if c.one_in(3) {
        let [one, other] = [of_places(c, places), of_places(c, places)];
        return if c.one_in(2) {
            one.and(other)
        } else {
            one.or(other)
        };
    }
    let other = match c.below(4) {
        0 => c.pick(places).clone(),
        1 if c.one_in(4) => lit(ScalarValue::Int64(None)),
        _ => lit(c.below(4) as i64),
    };
    let operators = [Operator::LtEq, Operator::Eq, Operator::NotEq, Operator::Gt];
    binary_expr(c.pick(places).clone(), *c.pick(&operators), other)
}

/// A filter of the pairs gives the pairs that are true for it, and only the boxes that have one.
#[test]
fn a_filter_says_which_pairs_are_needed() {
    let (some, no_box) = (Cell::new(0), Cell::new(0));
    let cases = generated(500, |c| {
        let places = ["st", "cb", "cb2"].map(col);
        (dataset(c), sizes(c), of_places(c, &places))
    });
    proptest!(ProptestConfig::with_cases(200), |((dataset, (tile, size), filter) in cases)| {
        if dataset.extent("row") * dataset.extent("col") == 0 {
            return Ok(());
        }
        let memory = Memory { dataset: &dataset, partitions: 2, batch_size: 2 };
        let product = Scheduled::statement(dots(&dataset, &entry_tiles(&dataset, tile))).unwrap();
        let action = ScheduledAction::Collect(product.in_boxes(&boxes(size)).unwrap());
        // The scan of the pairs alone, with the filter above it or without.
        let scan = |filter: Option<&DfExpr>| {
            let mut lowered = lower(&action, &memory).unwrap();
            let mut plan = &lowered.action.plan;
            while !matches!(plan, LogicalPlan::TableScan(_)) {
                plan = plan.inputs()[0];
            }
            let names = plan.schema().columns().into_iter().take(3);
            let renamed = names.zip(["st", "cb", "cb2"]).map(|(from, to)| DfExpr::from(from).alias(to));
            let rest = plan.schema().columns().into_iter().skip(3).map(DfExpr::from);
            let mut plan = LogicalPlanBuilder::from(plan.clone())
                .project(renamed.chain(rest).collect::<Vec<_>>())
                .unwrap();
            if let Some(filter) = filter {
                plan = plan.filter(filter.clone()).unwrap();
            }
            lowered.action.plan = plan.build().unwrap();
            lowered
        };
        let run = |filter| block_on(memory.engine().run(&scan(filter))).unwrap();
        let place = |row: &RecordBatch| {
            let number = |i: usize| row.column(i).as_primitive::<Int64Type>().value(0);
            [number(0), number(1), number(2)]
        };
        let by_place = |batches: Vec<RecordBatch>| {
            let rows = batches.iter().flat_map(|batch| (0..batch.num_rows()).map(|i| batch.slice(i, 1)));
            let rows: Vec<_> = rows.map(|row| (place(&row), row)).collect();
            let count = rows.len();
            let rows: BTreeMap<_, _> = rows.into_iter().collect();
            assert_eq!(rows.len(), count, "a pair is there twice");
            rows
        };
        let every = run(None);
        let schema = DFSchema::try_from(every[0].schema()).unwrap();
        let is_kept = memory.engine().frame(&scan(None).action, None);
        let is_kept = is_kept.into_parts().0.create_physical_expr(filter.clone(), &schema).unwrap();
        let expected = every.into_iter().map(|batch| {
            let kept = is_kept.evaluate(&batch).unwrap().into_array(batch.num_rows()).unwrap();
            filter_record_batch(&batch, kept.as_boolean()).unwrap()
        });
        let expected = by_place(expected.collect());
        let found = by_place(run(Some(&filter)));
        prop_assert_eq!(&found, &expected, "{}", filter);

        let plans = block_on(memory.engine().physical_plans(&scan(Some(&filter)))).unwrap();
        let mut pairs = Arc::clone(plans.last().unwrap());
        while let Some(below) = pairs.children().first().map(|below| Arc::clone(below)) {
            pairs = below;
        }
        let [one, other, strips] = size;
        let of_box = expected.keys().map(|[st, cb, cb2]| {
            [*st as usize / strips, *cb as usize / one, *cb2 as usize / other]
        });
        let of_box = of_box.collect::<BTreeSet<_>>().len();
        if of_box == 0 {
            no_box.set(no_box.get() + 1);
        } else {
            prop_assert_eq!(pairs.name(), "ReadPairsExec");
            prop_assert_eq!(pairs.output_partitioning().partition_count(), of_box);
            some.set(some.get() + 1);
        }
    });
    let (some, no_box) = (some.get(), no_box.get());
    assert!(
        some > 60 && no_box > 10,
        "{some} with a box, {no_box} without"
    );
}

/// Nothing else can read what a weight left out, or the number of a block.
#[test]
fn rows_that_can_be_missing_are_read_by_a_choice_alone() {
    let dataset = five_by_four();
    let memory = in_threes(&dataset);
    let tiles = entry_tiles(&dataset, [2, 3]);
    let dots = dots(&dataset, &tiles);
    let half = Scheduled::statement(half_of(&dots, &tiles, "<=")).unwrap();
    let boxed = half.in_boxes(&boxes([1, 1, 1])).unwrap();
    let left_out = boxed.leave_out().unwrap();
    let error = |frame: &Scheduled| {
        let action = ScheduledAction::Collect(frame.clone());
        lower(&action, &memory).unwrap_err().to_string()
    };
    let missing = "reading rows that can be missing is not built yet";
    assert!(error(&left_out).contains(missing));
    let at = [("cb", "cb"), ("cb2", "cb2"), ("a", "c"), ("b", "c2")];
    let copy = |of: &Scheduled| {
        let x = output(
            "x",
            [("a", "c"), ("b", "c2")],
            None,
            term([Expr::field("P", "x")]),
        );
        let blocks = [("cb", "cb"), ("cb2", "cb2")];
        let inputs = vec![read_at("P", of, at)];
        Scheduled::statement(statement(
            None,
            ["cb", "cb2", "c", "c2"],
            inputs,
            blocks,
            vec![x],
        ))
        .unwrap()
    };
    assert!(error(&copy(&left_out)).contains(missing));
    // The rows would have to be there, with nothing in them.
    assert!(error(&copy(&boxed)).contains("is not built yet"));
    let numbers = in_order(&tiles, "<=").0[0].frame.clone();
    assert!(error(&numbers).contains("the numbers of blocks as rows is not built yet"));
    let mut equal = whole_of(&left_out, &tiles, "<=");
    for output in &mut equal.outputs {
        let value = Expr::if_else(
            in_order(&tiles, "==").1,
            Expr::field("P", "x"),
            Expr::field("Q", "x"),
        );
        output.body = term([value]).into();
    }
    let equal = Scheduled::statement(equal).unwrap();
    assert!(error(&equal).contains("is not a choice between two reads of one frame"));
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
        memory.prints_its_plans(&action).map_err(TestCaseError::fail)?;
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
    let product = of_needed(product).unwrap();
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
    AggregateExec: mode=FinalPartitioned, gby=[cb@0 as cb, cb2@1 as cb2], aggr=[over(tile(dot))(pairs.0 y, pairs.1 y) as x]
      RepartitionExec: partitioning=Hash([cb@0, cb2@1], 3), input_partitions=4
        AggregateExec: mode=Partial, gby=[0 cb@0 as cb, 1 cb@1 as cb2], aggr=[over(tile(dot))(pairs.0 y, pairs.1 y) as x]
          ProjectionExec: expr=[0 cb@1 as 0 cb, 1 cb@2 as 1 cb, 0 y@3 as 0 y, 1 y@5 as 1 y]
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
