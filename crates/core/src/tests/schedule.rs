//! A scheduled action means what the unscheduled one does.

use std::cell::Cell;

use proptest::prelude::*;

use crate::expr;
use crate::frames::Action;
use crate::hail2::{Axis, MatrixTable, Table};
use crate::model::{ModelFrame, OnError, eval};
use crate::restrict::restrict;
use crate::schedule::{ScheduleError, schedule};
use crate::testing::Choices;
use crate::testing::frames::{Dataset, action, dataset, same};
use crate::testing::generated;
use crate::testing::hail2::{Method, Named, annotate, field, keep, pipeline, run, tracer};

fn evaluate(action: &Action, dataset: &Dataset) -> ModelFrame {
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    eval(action, &read, OnError::Raise).unwrap()
}

/// Schedule an action and compare the results. Whether it was one that is built.
fn check(action: &Action, dataset: &Dataset) -> Result<bool, TestCaseError> {
    let scheduled = match schedule(action, dataset) {
        Err(ScheduleError::NotBuilt { .. }) => return Ok(false),
        Err(ScheduleError::Frame(error)) => {
            prop_assert!(false, "{}\n{}", error, action);
            return Ok(false);
        }
        Ok(scheduled) => scheduled,
    };
    let meaning = scheduled.meaning().unwrap();
    let expected = evaluate(action, dataset);
    let checked = same(&expected, &evaluate(&meaning, dataset));
    prop_assert!(checked.is_ok(), "{:?}\n{}\n{}", checked, action, scheduled);
    Ok(true)
}

/// How many of the actions that came up are of forms that are built.
#[derive(Default)]
struct Share {
    built: Cell<u32>,
    all: Cell<u32>,
}

impl Share {
    fn count(&self, is_built: bool) {
        self.built.set(self.built.get() + u32::from(is_built));
        self.all.set(self.all.get() + 1);
    }

    fn assert_above(&self, percent: u32) {
        let (built, all) = (self.built.get(), self.all.get());
        assert!(built * 100 > all * percent, "{built} of {all}");
    }
}

#[test]
fn a_scheduled_pipeline_means_the_same() {
    let share = Share::default();
    let programs = generated(500, |c| {
        let dataset = dataset(c);
        let methods = pipeline(c, &dataset);
        (dataset, methods)
    });
    proptest!(ProptestConfig::with_cases(500), |((dataset, methods) in programs)| {
        let mt = run(&methods, &dataset);
        for table in [mt.rows(), mt.cols().unwrap()] {
            // It does not count on what `restrict` did.
            share.count(check(&table.collect(), &dataset)?);
            share.count(check(&restrict(&table.collect()).unwrap(), &dataset)?);
        }
    });
    share.assert_above(97);
}

#[test]
fn a_scheduled_action_means_the_same() {
    let share = Share::default();
    let programs = generated(600, |c| {
        let dataset = dataset(c);
        let action = action(c, &dataset);
        (dataset, action)
    });
    proptest!(ProptestConfig::with_cases(1000), |((dataset, action) in programs)| {
        share.count(check(&action, &dataset)?);
        share.count(check(&restrict(&action).unwrap(), &dataset)?);
    });
    share.assert_above(30);
}

fn scheduled(table: &Table) -> String {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let action = restrict(&table.collect()).unwrap();
    schedule(&action, &dataset).unwrap().to_string()
}

fn after(methods: &[Method]) -> MatrixTable {
    run(methods, &dataset(&mut Choices::new(vec![4, 3])))
}

#[test]
fn the_tracer_is_one_pass_over_the_rows() {
    let mt = after(&tracer(0.01, 0.95));
    let cols = "\
F0[col] = read C.{s, pop, is_case, w}[col]
F1 = compact(F0, (pop == \"EUR\"))    # with up
F2.s[][col] = F1.s[col]    # materialize
F2.pop[][col] = F1.pop[col]
F2.is_case[][col] = F1.is_case[col]
F2.w[][col] = F1.w[col]
F2.at[][col] = F1.up[col]
F3[row] = read R.{AF}[row], E.{GT, DP}[row][F2.at[][col]]
F4 = compact(F3, (AF > 0.01))    # with up
F5 = F4 + a0[row] += count() over col
        + a1[row] += count() over col  weight is_defined(F4.GT[row][col])
F6 = F5 + cr[row] = (if (F5.a0[row] == 0) then NA else (F5.a1[row] / F5.a0[row]))
F7 = compact(F6, (cr > 0.95))    # with up_2
F8.a0[][col] += mean(F7.DP[row][col]) over row    # materialize
F9.s[col] = F2.s[][col]
F9.pop[col] = F2.pop[][col]
F9.is_case[col] = F2.is_case[][col]
F9.w[col] = F2.w[][col]
F9.dp[col] = F8.a0[][col]
collect F9
";
    assert_eq!(scheduled(&mt.cols().unwrap()), cols);
    let rows = "\
F0[col] = read C.{pop}[col]
F1 = compact(F0, (pop == \"EUR\"))    # with up
F2.at[][col] = F1.up[col]    # materialize
F3[row] = read R.{rid, AF, gene}[row], E.{GT}[row][F2.at[][col]]
F4 = compact(F3, (AF > 0.01))    # with up
F5 = F4 + a0[row] += count() over col
        + a1[row] += count() over col  weight is_defined(F4.GT[row][col])
F6 = F5 + cr[row] = (if (F5.a0[row] == 0) then NA else (F5.a1[row] / F5.a0[row]))
F7 = compact(F6, (cr > 0.95))    # with up_2
F8.rid[row] = F7.rid[row]
F8.AF[row] = F7.AF[row]
F8.gene[row] = F7.gene[row]
F8.cr[row] = F7.cr[row]
collect F8
";
    assert_eq!(scheduled(&mt.rows()), rows);
}

fn mean(name: &str) -> Named {
    Named::aggregate("mean", [field(name)], None)
}

fn passes(methods: &[Method]) -> usize {
    let printed = scheduled(&after(methods).cols().unwrap());
    printed.matches("E.{").count()
}

#[test]
fn reductions_share_a_pass_unless_one_needs_the_other() {
    let dp = annotate(Axis::Cols, "dp", mean("DP"));
    assert_eq!(
        passes(&[dp.clone(), annotate(Axis::Cols, "y2", mean("y"))]),
        1
    );
    let above = expr::Expr::apply("<", [field("dp"), field("y")]);
    let above = Named::aggregate("count", [], Some(above));
    assert_eq!(passes(&[dp.clone(), annotate(Axis::Cols, "n", above)]), 2);
    // Which samples are kept follows from the first pass.
    let deep = expr::Expr::apply("is_defined", [field("dp")]);
    let methods = [
        dp,
        keep(Axis::Cols, deep),
        annotate(Axis::Rows, "m", mean("DP")),
        annotate(
            Axis::Cols,
            "y2",
            Named::aggregate("sum", [field("m")], None),
        ),
    ];
    assert_eq!(passes(&methods), 2);
}

#[test]
fn a_form_that_is_not_built_is_an_error_that_names_it() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let mt = after(&[
        annotate(Axis::Rows, "all", mean("DP")),
        keep(Axis::Cols, field("is_case")),
        annotate(Axis::Rows, "cases", mean("DP")),
    ]);
    let action = restrict(&mt.rows().collect()).unwrap();
    let error = schedule(&action, &dataset).unwrap_err().to_string();
    let expected = "(col, row).{DP}: entries at two sets of columns in one pass is not built yet";
    assert_eq!(error, expected);
}
