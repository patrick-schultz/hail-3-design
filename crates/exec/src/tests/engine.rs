//! A Hail 2 pipeline gives what Hail 2 defines, through every pass and DataFusion.

use std::cell::Cell;

use hail_core::hail2::{Axis, Table};
use hail_core::schedule::ScheduleError;
use hail_core::testing::frames::{dataset, same};
use hail_core::testing::generated;
use hail_core::testing::hail2::{Reference, pipeline, run, tracer};
use proptest::prelude::*;

use super::source::{Memory, five_by_four, in_threes};
use crate::engine::{PlanError, plan};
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
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
    )| {
        let memory = Memory { dataset: &dataset, partitions, batch_size };
        let reference = methods.iter().fold(Reference::new(&dataset), |on, method| on.call(method));
        let mt = run(&methods, &dataset);
        for (axis, table) in [(Axis::Rows, mt.rows()), (Axis::Cols, mt.cols().unwrap())] {
            let action = table.collect();
            let lowered = match plan(&action, &dataset, &memory) {
                Err(
                    PlanError::Schedule(ScheduleError::NotBuilt { .. })
                    | PlanError::Lower(LowerError::NotBuilt { .. }),
                ) => {
                    not_built.set(not_built.get() + 1);
                    continue;
                }
                lowered => lowered,
            };
            let found = lowered.map_err(|error| error.to_string());
            let found = found.and_then(|lowered| memory.run_lowered(&lowered));
            let checked = found.and_then(|found| same(&reference.table(axis), &found));
            prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
            ran.set(ran.get() + 1);
        }
    });
    let (ran, not_built) = (ran.get(), not_built.get());
    assert!(ran > 9 * not_built, "{ran} ran, and {not_built} did not");
}

#[test]
fn the_tracer_reads_the_entries_once_and_joins_nothing() {
    let dataset = five_by_four();
    let memory = in_threes(&dataset);
    let mt = run(&tracer(0.01, 0.95), &dataset);
    let plans =
        |table: Table| memory.physical_plans(&plan(&table.collect(), &dataset, &memory).unwrap());
    let (rows, cols) = (plans(mt.rows()), plans(mt.cols().unwrap()));
    for plan in [&rows, &cols] {
        // The columns, and the rows with their entries.
        assert_eq!(plan.matches("partitions=3").count(), 2, "{plan}");
        assert!(
            !plan.contains("Join") && !plan.contains("Repartition"),
            "{plan}"
        );
        // The call rate is computed once, though the filter and the result both use it.
        assert_eq!(plan.matches("over(count)").count(), 1, "{plan}");
        assert_eq!(plan.matches("take_places(GT").count(), 1, "{plan}");
        // The filter on a stored field is directly on the scan.
        let lines: Vec<&str> = plan.lines().map(str::trim).collect();
        let is_scan = |line: &&str| line.contains("partitions=3");
        let scan = lines.iter().rposition(is_scan).unwrap();
        assert!(lines[scan - 1].starts_with("FilterExec: AF"), "{plan}");
    }
    // `mt.rows()` never reads the depths. Its rows stay in order.
    assert!(!rows.contains("DP"), "{rows}");
    let result = rows.split("\n\n").last().unwrap();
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
