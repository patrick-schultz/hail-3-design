//! A scheduled action means what the unscheduled one does.

use std::cell::Cell;

use proptest::prelude::*;

use crate::expr;
use crate::frames::{Action, Frame, THIS};
use crate::hail2::{Axis, MatrixTable, Table};
use crate::model::{ModelFrame, OnError, eval};
use crate::restrict::restrict;
use crate::schedule::{ScheduleError, schedule};
use crate::testing::Choices;
use crate::testing::frames::{
    Dataset, action, at, dataset, dimension, input, same, statement, term, var,
};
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
    share.assert_above(98);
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
    share.assert_above(40);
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

#[test]
fn a_sort_of_the_columns_is_of_their_lists() {
    let mt = after(&[
        annotate(Axis::Cols, "dp", mean("DP")),
        Method::KeyColsBy(vec!["pop".into(), "s".into()]),
    ]);
    let cols = "\
F0[col] = read C.{pop, s, is_case, w}[col]
F1.pop[][col] = F0.pop[col]    # materialize
F1.s[][col] = F0.s[col]
F1.is_case[][col] = F0.is_case[col]
F1.w[][col] = F0.w[col]
F1.at[][col] = col
F2[row] = read E.{DP}[row][col]
F3.a0[][col] += mean(F2.DP[row][col]) over row    # materialize
F4.s[col] = F1.s[][col]
F4.pop[col] = F1.pop[][col]
F4.is_case[col] = F1.is_case[][col]
F4.w[col] = F1.w[][col]
F4.a0[col] = F3.a0[][col]
F5 = sort(F4, pop, s)    # with up
F6.s[][col] = F5.s[col]    # materialize
F6.pop[][col] = F5.pop[col]
F6.is_case[][col] = F5.is_case[col]
F6.w[][col] = F5.w[col]
F6.a0[][col] = F5.a0[col]
F6.at[][col] = F5.up[col]
F7.s[col] = F6.s[][col]
F7.pop[col] = F6.pop[][col]
F7.is_case[col] = F6.is_case[][col]
F7.w[col] = F6.w[][col]
F7.dp[col] = F6.a0[][col]
collect F7
";
    assert_eq!(scheduled(&mt.cols().unwrap()), cols);
    // Nothing has the entries in lists, so the columns are the rows of a table.
    let alone = after(&[Method::KeyColsBy(vec!["s".into()])]);
    let cols = "\
F0[col] = read C.{s, pop, is_case, w}[col]
F1 = sort(F0, s)    # with up
F2.s[col] = F1.s[col]
F2.pop[col] = F1.pop[col]
F2.is_case[col] = F1.is_case[col]
F2.w[col] = F1.w[col]
collect F2
";
    assert_eq!(scheduled(&alone.cols().unwrap()), cols);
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

/// The entries are read once, and the statement that needs fewer columns says which.
#[test]
fn a_pass_can_use_the_entries_at_several_sets_of_columns() {
    let less = expr::Expr::apply("-", [field("y"), field("all")]);
    let has_pop = expr::Expr::apply("is_defined", [field("pop")]);
    let mt = after(&[
        annotate(Axis::Rows, "all", mean("DP")),
        keep(Axis::Cols, field("is_case")),
        annotate(Axis::Entries, "z", less),
        annotate(Axis::Rows, "cases", mean("z")),
        keep(Axis::Cols, has_pop),
        annotate(Axis::Rows, "both", mean("z")),
    ]);
    let rows = "\
F0[row] = read R.{rid, AF, gene}[row], E.{DP, y}[row][col]
F1 = F0 + a0[row] += mean(F0.DP[row][col]) over col
F2[col] = read C.{pop, is_case}[col]
F3 = compact(F2, is_case)    # with up
F4.pop[][col] = F3.pop[col]    # materialize
F4.at[][col] = F3.up[col]
F5 = F1 + z[row][col] = (F1.y[row][F4.at[][col]] - F1.a0[row])
F6 = F5 + a0_2[row] += mean(F5.z[row][col]) over col
F7.pop[col] = F4.pop[][col]
F7.at[col] = F4.at[][col]
F8 = compact(F7, is_defined(pop))    # with up
F9.at[][col] = F8.at[col]    # materialize
F9.at_2[][col] = F8.up[col]
F10 = F6 + a0_3[row] += mean(F6.z[row][F9.at_2[][col]]) over col
F11.rid[row] = F10.rid[row]
F11.AF[row] = F10.AF[row]
F11.gene[row] = F10.gene[row]
F11.all[row] = F10.a0[row]
F11.cases[row] = F10.a0_2[row]
F11.both[row] = F10.a0_3[row]
collect F11
";
    assert_eq!(scheduled(&mt.rows()), rows);
}

#[test]
fn columns_can_be_filtered_by_a_value_that_is_the_same_for_all() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let over = |var_: &'static str, frame: &Frame, to, outputs| {
        let inputs = vec![input("I", frame, [(var_, var(var_))])];
        Frame::index(statement(
            [(var_, dimension(frame, var_))],
            inputs,
            to,
            outputs,
        ))
        .unwrap()
    };
    let rid = || term([expr::Expr::field("I", "rid")]);
    let total = over("row", &dataset.rows, at([]), [("n", Some("sum"), rid())]);
    let copy = statement(
        [("col", dimension(&dataset.cols, "col"))],
        vec![
            input("C", &dataset.cols, [("col", var("col"))]),
            input("N", &total, []),
        ],
        at([("col", var("col"))]),
        [("n", None, term([expr::Expr::field("N", "n")]))],
    );
    let keep = expr::Expr::apply("is_defined", [expr::Expr::field(THIS, "n")]);
    let kept = Frame::index(copy).unwrap().compact(&keep, "up").unwrap();
    let n = || term([expr::Expr::field("I", "n")]);
    let sum = over("col", &kept, at([]), [("x", Some("sum"), n())]);
    assert!(check(&Action::Collect(sum), &dataset).unwrap());
}

#[test]
fn a_form_that_is_not_built_is_an_error_that_names_it() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let sorted = dataset.rows.sort(&["gene".into()], "up").unwrap();
    let error = schedule(&Action::Collect(sorted), &dataset).unwrap_err();
    let expected = "(row).{rid, AF, gene, up}: returning an index field is not built yet";
    assert_eq!(error.to_string(), expected);
}
