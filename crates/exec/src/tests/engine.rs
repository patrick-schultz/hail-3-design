//! A Hail 2 pipeline over a stored dataset gives what Hail 2 defines, through every pass and
//! DataFusion.

use std::cell::Cell;

use datafusion::physical_plan::displayable;
use hail_core::expr::Expr;
use hail_core::hail2::{Axis, MatrixTable, Table};
use hail_core::schedule::ScheduleError;
use hail_core::testing::frames::{dataset, same};
use hail_core::testing::generated;
use hail_core::testing::hail2::{
    Method, Named, Reference, annotate, field, keep, pipeline, tracer,
};
use hail_core::testing::stored::denote;
use proptest::prelude::*;

use super::source::five_by_four;
use super::stored::{block_on, engine, matrix_table, store, store_table};
use crate::engine::{EngineError, PlanError};
use crate::lower::LowerError;

#[test]
fn a_pipeline_gives_what_hail_2_defines() {
    let (ran, not_built) = (Cell::new(0), Cell::new(0));
    let programs = generated(500, |c| {
        let dataset = dataset(c);
        let methods = if c.one_in(20) {
            tracer(0.5, 0.6)
        } else {
            pipeline(c, &dataset)
        };
        (dataset, methods)
    });
    let config = ProptestConfig::with_cases(500);
    proptest!(config, |(
        (dataset, methods) in programs,
        files in 1..4_usize,
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
    )| {
        let engine = engine(partitions, batch_size);
        let stored = block_on(store(&engine, &dataset, files)).unwrap();
        let ht = block_on(store_table(&engine, &dataset, files)).unwrap();
        let call = |mt: MatrixTable, method: &Method| method.in_table(&ht).call(&mt).unwrap();
        let mt = methods.iter().fold(matrix_table(&stored), call);
        let reference = methods.iter().fold(Reference::new(&dataset), |on, method| on.call(method));
        for (axis, table) in [(Axis::Rows, mt.rows()), (Axis::Cols, mt.cols().unwrap())] {
            let action = table.collect();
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
    });
    let (ran, not_built) = (ran.get(), not_built.get());
    assert!(ran > 49 * not_built, "{ran} ran, and {not_built} did not");
}

/// The entries are read once and at every column. The aggregates of fewer columns share one gather.
#[test]
fn aggregates_over_two_sets_of_columns_are_one_pass() {
    let engine = engine(3, 2);
    let stored = block_on(store(&engine, &five_by_four(), 3)).unwrap();
    let mean = |of: &str| Named::aggregate("mean", [field(of)], None);
    let deep = Expr::apply(">", [field("DP"), field("rid")]);
    let methods = [
        annotate(Axis::Rows, "all", mean("DP")),
        keep(Axis::Cols, field("is_case")),
        Method::Annotate(
            Axis::Rows,
            vec![
                ("cases".into(), mean("DP")),
                ("deep".into(), Named::aggregate("count", [], Some(deep))),
            ],
        ),
    ];
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = methods.iter().fold(matrix_table(&stored), call);
    let plans = block_on(async {
        let lowered = engine.lower(&mt.rows().collect()).await.unwrap();
        engine.physical_plans(&lowered).await.unwrap()
    });
    let plan = plans.last().unwrap();
    let plan = displayable(plan.as_ref()).indent(false).to_string();
    assert_eq!(plan.matches("file_type=parquet").count(), 1, "{plan}");
    assert_eq!(plan.matches("take_places(").count(), 1, "{plan}");
    assert!(!plan.contains("Join"), "{plan}");
}

/// The columns by themselves are not wide, and entries are, though few of them are kept.
#[test]
fn a_plan_is_as_wide_as_the_lists_it_reads() {
    let engine = engine(3, 2);
    let stored = block_on(store(&engine, &five_by_four(), 3)).unwrap();
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = tracer(0.01, 0.95).iter().fold(matrix_table(&stored), call);
    let widths = |table: Table| {
        let lowered = block_on(engine.lower(&table.collect())).unwrap();
        let mut widths = lowered.materialized.iter().map(|(step, _)| step.width);
        (widths.by_ref().collect::<Vec<_>>(), lowered.action.width)
    };
    assert_eq!(widths(mt.rows()), (vec![1], 4));
    // The mean depths are computed first.
    assert_eq!(widths(mt.cols().unwrap()), (vec![1, 4], 1));
}

#[test]
fn the_tracer_reads_the_entries_once_and_joins_nothing() {
    let engine = engine(3, 2);
    let stored = block_on(store(&engine, &five_by_four(), 3)).unwrap();
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = tracer(0.01, 0.95).iter().fold(matrix_table(&stored), call);
    let plans = |table: Table| {
        let plans = block_on(async {
            let lowered = engine.lower(&table.collect()).await.unwrap();
            engine.physical_plans(&lowered).await.unwrap()
        });
        let printed = plans
            .iter()
            .map(|plan| displayable(plan.as_ref()).indent(false).to_string());
        printed.collect::<Vec<_>>().join("\n")
    };
    let (rows, cols) = (plans(mt.rows()), plans(mt.cols().unwrap()));
    for plan in [&rows, &cols] {
        // The columns, and the rows with their entries.
        let scans = plan
            .lines()
            .filter(|line| line.contains("file_type=parquet"));
        let scans: Vec<&str> = scans.collect();
        assert_eq!(scans.len(), 2, "{plan}");
        assert!(
            !plan.contains("Join") && !plan.contains("Repartition"),
            "{plan}"
        );
        // The call rate is computed once, though the filter and the result both use it.
        assert_eq!(plan.matches("over(count)").count(), 1, "{plan}");
        assert_eq!(plan.matches("take_places(GT").count(), 1, "{plan}");
        // The filters on stored fields are part of the scans, and skip what they can by its range.
        assert!(scans[0].contains("predicate=pop"), "{plan}");
        assert!(scans[1].contains("predicate=AF"), "{plan}");
        assert!(scans[1].contains("AF_max@0 > 0.01"), "{plan}");
        assert!(!plan.contains("FilterExec: AF"), "{plan}");
    }
    // `mt.rows()` never reads the depths. Its rows stay in order.
    assert!(!rows.contains("DP"), "{rows}");
    let result = rows.split("\n\n").last().unwrap();
    // The merge reads one partition after another, and all of them run.
    let lines: Vec<&str> = result.lines().map(str::trim_start).collect();
    assert!(lines[1].starts_with("SortPreservingMergeExec"), "{result}");
    assert!(lines[2].starts_with("BufferExec"), "{result}");
    assert!(
        !result.contains("SortExec") && !result.contains("Coalesce"),
        "{result}"
    );
    // In `mt.cols()` the partial means are the only thing that partitions exchange.
    let result = cols.split("\n\n").nth(1).unwrap();
    assert_eq!(
        result.matches("CoalescePartitionsExec").count(),
        1,
        "{result}"
    );
}

/// A filter on what is found in a table is part of the scan, so the entries of a row that it drops are
/// not decoded.
#[test]
fn a_small_table_is_searched_and_not_joined() {
    let (engine, dataset) = (engine(3, 2), five_by_four());
    let stored = block_on(store(&engine, &dataset, 3)).unwrap();
    let ht = block_on(store_table(&engine, &dataset, 1)).unwrap();
    let found = |key: &str, name: &str| Named::lookup(ht.clone(), field(key), name);
    let known = Expr::apply("is_defined", [field("score")]);
    let sized = Expr::apply("*", [field("DP"), field("size")]);
    let methods = [
        annotate(Axis::Rows, "score", found("gene", "score")),
        annotate(Axis::Rows, "size", found("gene", "size")),
        keep(Axis::Rows, known),
        annotate(Axis::Rows, "m", Named::aggregate("mean", [sized], None)),
    ];
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = methods.iter().fold(matrix_table(&stored), call);
    let plans = block_on(async {
        let lowered = engine.lower(&mt.rows().collect()).await.unwrap();
        engine.physical_plans(&lowered).await.unwrap()
    });
    let plan = plans.last().unwrap();
    let plan = displayable(plan.as_ref()).indent(false).to_string();
    for operator in ["Join", "Repartition", "SortExec", "FilterExec"] {
        assert!(!plan.contains(operator), "{plan}");
    }
    let (computed, predicate) = plan.split_once("predicate=").unwrap();
    assert!(predicate.starts_with("take_place("), "{plan}");
    // Two lookups of one key are one search.
    assert_eq!(computed.matches("search(").count(), 1, "{plan}");
}
