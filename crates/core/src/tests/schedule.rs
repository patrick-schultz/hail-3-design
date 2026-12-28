//! A scheduled action means what the unscheduled one does.

use std::cell::Cell;

use proptest::prelude::*;

use crate::expr;
use crate::frames::{Action, Cuts, Dimension, Frame, FrameKind, ScheduledKind, Subscript, THIS};
use crate::hail2::{Axis, MatrixTable, Table};
use crate::layout::Layout;
use crate::model::{ModelField, ModelFrame, OnError, eval, eval_in_blocks};
use crate::restrict::restrict;
use crate::schedule::{Limits, Metadata, ScheduleError, schedule};
use crate::testing::Choices;
use crate::testing::frames::{
    Dataset, action, at, dataset, dimension, input, same, statement, term, through, var, weighted,
    with_sites,
};
use crate::testing::generated;
use crate::testing::hail2::{
    Method, Named, Reference, annotate, field, keep, pipeline, pipeline_on, run, run_on, tracer,
    variant_dataset,
};
use crate::types::{HailType, Name, Value};

fn evaluate(action: &Action, dataset: &Dataset) -> ModelFrame {
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    eval(action, &read, OnError::Raise).unwrap()
}

/// Schedule an action and compare the results. Whether it was one that is built.
fn check(action: &Action, dataset: &Dataset) -> Result<bool, TestCaseError> {
    check_within(action, dataset, Limits::default())
}

fn check_within(action: &Action, dataset: &Dataset, limits: Limits) -> Result<bool, TestCaseError> {
    let scheduled = match schedule(action, dataset, limits) {
        Err(ScheduleError::NotBuilt { .. }) => return Ok(false),
        Err(error) => {
            prop_assert!(false, "{}\n{}", error, action);
            return Ok(false);
        }
        Ok(scheduled) => scheduled,
    };
    let meaning = scheduled.meaning().unwrap();
    let expected = evaluate(action, dataset);
    // The stored strips are cut where they are, and a schedule only cuts blocks of its own.
    let split = |_: &Dimension, blocks: &Dimension, count| {
        let size = limits.tile[usize::from(!blocks.is_counted())];
        let is_new = blocks.stored().is_none();
        (size..count).step_by(size).filter(|_| is_new).collect()
    };
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    let found = eval_in_blocks(&meaning, &read, &split, OnError::Raise).unwrap();
    let checked = same(&expected, &found);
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

/// Limits by which most tables are not small, and most matrices are in blocks.
fn tight() -> impl Strategy<Value = Limits> {
    let limits = |(max_small, partitions, tile, product_box, workers)| Limits {
        max_small,
        partitions,
        max_held: 0,
        tile,
        product_box,
        workers,
    };
    let small = prop::sample::select(vec![0, 0, 20, 60]);
    let up_to = |most: usize| 1..=most;
    (
        small,
        up_to(4),
        [up_to(4), up_to(4)],
        [up_to(3), up_to(3), up_to(3)],
        up_to(3),
    )
        .prop_map(limits)
}

#[test]
fn a_scheduled_pipeline_means_the_same() {
    let (share, joining, grouping) = (Share::default(), Share::default(), Share::default());
    let programs = generated(500, |c| {
        let dataset = dataset(c);
        let methods = pipeline(c, &dataset);
        (dataset, methods)
    });
    let config = ProptestConfig::with_cases(500);
    proptest!(config, |((dataset, methods) in programs, tight in tight())| {
        let mt = run(&methods, &dataset);
        for table in [mt.rows(), mt.cols().unwrap()] {
            // It does not count on what `restrict` did.
            share.count(check(&table.collect(), &dataset)?);
            let restricted = restrict(&table.collect()).unwrap();
            let is_built = check(&restricted, &dataset)?;
            share.count(is_built);
            grouping.count(is_built && has_groups(&restricted));
            joining.count(check_within(&restricted, &dataset, tight)?);
        }
    });
    share.assert_above(98);
    joining.assert_above(50);
    grouping.assert_above(15);
}

fn has_groups(action: &Action) -> bool {
    let is_group = |frame: &&Frame| matches!(frame.kind(), FrameKind::Group { .. });
    action.frames().iter().any(is_group)
}

#[test]
fn a_scheduled_action_means_the_same() {
    let (share, joining) = (Share::default(), Share::default());
    let programs = generated(600, |c| {
        let dataset = dataset(c);
        let action = action(c, &dataset);
        (dataset, action)
    });
    let config = ProptestConfig::with_cases(1000);
    proptest!(config, |((dataset, action) in programs, tight in tight())| {
        let restricted = restrict(&action).unwrap();
        share.count(check(&action, &dataset)?);
        share.count(check(&restricted, &dataset)?);
        joining.count(check_within(&action, &dataset, tight)?);
        joining.count(check_within(&restricted, &dataset, tight)?);
    });
    share.assert_above(40);
    joining.assert_above(30);
}

/// Methods, and the matrix of relatedness by the calls after them.
fn relatedness(methods: &[Method], dataset: &Dataset) -> Option<Action> {
    let reference = Reference::new(dataset);
    let reference = methods.iter().fold(reference, |on, method| on.call(method));
    let (call, _) = reference.relatedness()?;
    let mt = run(methods, dataset);
    let call = mt.field(&call).unwrap();
    Some(mt.genetic_relatedness_matrix(&call).unwrap().collect())
}

#[test]
fn a_scheduled_matrix_means_the_same() {
    let (share, in_blocks) = (Share::default(), Share::default());
    let programs = generated(600, |c| {
        let dataset = dataset(c);
        let methods = pipeline(c, &dataset);
        (dataset, methods)
    });
    let config = ProptestConfig::with_cases(400);
    proptest!(config, |((dataset, methods) in programs, tight in tight())| {
        if let Some(action) = relatedness(&methods, &dataset) {
            share.count(check(&action, &dataset)?);
            share.count(check(&restrict(&action).unwrap(), &dataset)?);
            in_blocks.count(check_within(&action, &dataset, tight)?);
            in_blocks.count(check_within(&restrict(&action).unwrap(), &dataset, tight)?);
        }
    });
    assert!(share.all.get() > 200, "{}", share.all.get());
    share.assert_above(95);
    // The others look something up in a table that is not small.
    in_blocks.assert_above(75);
}

/// The rows are read at two variables over the columns, and what the dot reads is computed once. The number
/// of rows is a pass of its own, since every output of a statement reduces the same variables.
#[test]
fn a_product_ends_a_pass_and_reads_its_rows_twice() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let action = relatedness(&[keep(Axis::Cols, field("is_case"))], &dataset).unwrap();
    let action = restrict(&action).unwrap();
    let scheduled = |max_held| {
        let limits = Limits {
            max_held,
            ..Limits::default()
        };
        schedule(&action, &dataset, limits)
    };
    let found = scheduled(3 * 3 * 8).unwrap().to_string();
    let product = found.lines().skip_while(|line| !line.contains("coalesce"));
    let product: Vec<&str> = product.collect();
    assert_eq!(
        product.join("\n"),
        "\
F9 = F8 + z[row][col] = coalesce(((to_float64(F8.gt[row][col]) - F8.mean[row]) / F8.sd[row]), 0.0)
F10.z[][col, col_2] += dot(F9.z[row][col], F9.z[row][col_2]) over row    # in 1 task
F11[row] = read E.{GT}[row][F2.at[][col]]
F12 = F11 + gt[row][col] = n_alt_alleles(F11.GT[row][col])
F13 = F12 + a0[row] += sum(F12.gt[row][col]) over col
         + a1[row] += count() over col  weight is_defined(F12.gt[row][col])
F14 = compact(F13, ((a0 > 0) & (a0 < (2 * a1))))    # with up
F15.called[] += count() over row    # materialize
F16.x[][row, col] = (F10.z[][row, col] / (to_float64(F15.called[]) / 2.0))
collect F16"
    );
    // Each of several workers adds up a part of the rows.
    let limits = Limits {
        workers: 6,
        ..Limits::default()
    };
    let on_workers = schedule(&action, &dataset, limits).unwrap().to_string();
    assert!(
        on_workers.contains("over row    # in 6 tasks"),
        "{on_workers}"
    );
    // A task may hold no more than this. What is after the product is done to each tile of it.
    let in_blocks = scheduled(3 * 3 * 8 - 1).unwrap().to_string();
    let product = in_blocks.lines().filter(|line| {
        ["F10", "F11", "F12", "F13", "F19", "collect"]
            .iter()
            .any(|name| line.starts_with(name))
    });
    let product: Vec<&str> = product.collect();
    assert_eq!(
        product.join("\n"),
        "\
F10.z[st, cb][row, col] = F9.z[row][col]    # materialize as tiles of 256 by 4096
F11[col] = blocks of col    # with i
F12.z[cb, cb_2][col, col_2] += dot(F10.z[st, cb][row, col], F10.z[st, cb_2][row, col_2]) over st, row  \
         weight (F11.i[cb] <= F11.i[cb_2])  else 0.0    boxes (cb: 4, cb_2: 4, st: 64)
F13.z[cb, cb_2][row, col] = (if (F11.i[cb] <= F11.i[cb_2]) then F12.z[cb, cb_2][row, col] \
         else F12.z[cb_2, cb][col, row])
F19.x[cb, cb_2][row, col] = (F13.z[cb, cb_2][row, col] / (to_float64(F18.called[]) / 2.0))
collect F19"
    );
}

/// `dot` commutes, so the one along the first variable can be put first. One that is along both cannot.
#[test]
fn a_product_is_of_the_columns_with_themselves() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let case = expr::Expr::field(THIS, "is_case");
    let cases = dataset.cols.compact(&case, "up").unwrap();
    let col = |of: &Frame| dimension(of, "col");
    let limits = Cell::new(Limits::default());
    let products = |over: [Dimension; 2], at_b: Subscript, to: &[(&str, &str)], bodies: Vec<_>| {
        let mut inputs = vec![
            input(
                "X",
                &dataset.entries,
                [("row", var("r")), ("col", var("a"))],
            ),
            input("Y", &dataset.entries, [("row", var("r")), ("col", at_b)]),
        ];
        if over[1] == col(&cases) {
            inputs.push(input("C", &cases, [("col", var("b"))]));
        }
        let [a, b] = over;
        let to = to.iter().map(|(role, at)| ((*role).into(), var(at)));
        let vars = [("r", dimension(&dataset.rows, "row")), ("a", a), ("b", b)];
        let mut dots = statement(vars, inputs, to.collect(), []);
        let names = ["k", "l"].into_iter().take(bodies.len());
        dots.outputs = names
            .map(|name| (name.into(), Some("dot".into())))
            .collect();
        dots.branches[0].values = bodies;
        let action = Action::Collect(Frame::index(dots).unwrap());
        let found = schedule(&action, &dataset, limits.get());
        found.map(|found| found.to_string()).map_err(|error| {
            let ScheduleError::NotBuilt { form, .. } = error else {
                panic!("{error}")
            };
            form
        })
    };
    let product = |over, at_b, to: &[(&str, &str)], body| products(over, at_b, to, vec![body]);
    let float = |input| expr::Expr::apply("to_float64", [expr::Expr::field(input, "DP")]);
    let (x, y) = (float("X"), float("Y"));
    let all = || [col(&dataset.cols), col(&dataset.cols)];
    let both = [("row", "a"), ("col", "b")];
    let plain = |args: [&expr::Expr; 2]| term(args.map(Clone::clone));
    let of = |body| product(all(), var("b"), &both, body);

    let found = of(plain([&x, &y])).unwrap();
    assert!(found.contains("over row"), "{found}");
    assert_eq!(of(plain([&y, &x])).unwrap(), found);

    // What is stored is computed first, and once if both are the same.
    limits.set(Limits {
        max_held: 0,
        ..Limits::default()
    });
    let stored = |args| {
        let found = of(plain(args)).unwrap();
        let lines = found
            .lines()
            .skip(1)
            .take_while(|line| !line.contains("dot") && !line.contains("blocks of"));
        lines.map(String::from).collect::<Vec<_>>()
    };
    let computed = [
        "F1.x0[row][col] = to_float64(F0.DP[row][col])",
        "F2.x0[st, cb][row, col] = F1.x0[row][col]    # materialize as tiles of 256 by 4096",
    ];
    assert_eq!(stored([&x, &y]), computed);
    let twice = expr::Expr::apply("+", [y.clone(), y.clone()]);
    let computed = [
        "F1.x0[row][col] = to_float64(F0.DP[row][col])",
        "F1.x1[row][col] = (to_float64(F0.DP[row][col]) + to_float64(F0.DP[row][col]))",
        "F2.x0[st, cb][row, col] = F1.x0[row][col]    # materialize as tiles of 256 by 4096",
        "F2.x1[st, cb][row, col] = F1.x1[row][col]",
    ];
    assert_eq!(stored([&x, &twice]), computed);
    // Half of a product is computed only if it is of one thing with itself.
    let is_half = |args| of(plain(args)).unwrap().contains("else 0.0");
    assert!(is_half([&x, &y]) && !is_half([&x, &twice]));
    // One set of boxes computes all of the products of a pass, so that has to be true for each.
    let twice_y = expr::Expr::apply("+", [y.clone(), y.clone()]);
    let twice_x = expr::Expr::apply("+", [x.clone(), x.clone()]);
    let is_half = |bodies: Vec<_>| {
        let found = products(all(), var("b"), &both, bodies).unwrap();
        assert_eq!(found.matches("dot(").count(), 2, "{found}");
        found.contains("else 0.0")
    };
    assert!(is_half(vec![plain([&x, &y]), plain([&twice_x, &twice_y])]));
    assert!(!is_half(vec![plain([&x, &y]), plain([&x, &twice_y])]));
    assert!(!is_half(vec![plain([&x, &twice_y]), plain([&x, &y])]));
    limits.set(Limits::default());

    let sum = expr::Expr::apply("+", [x.clone(), y.clone()]);
    assert_eq!(
        of(plain([&sum, &y])).unwrap_err(),
        "a dot of values that vary along the same columns"
    );
    let one = expr::Expr::Literal(HailType::Float64, Value::Float64(1.0));
    assert_eq!(
        of(weighted([x.clone(), y.clone()], one)).unwrap_err(),
        "a reduction to two column variables that is not a plain dot"
    );
    let over = [col(&dataset.cols), col(&cases)];
    assert_eq!(
        product(over, through("C", "up"), &both, plain([&x, &y])).unwrap_err(),
        "a frame over two sets of columns"
    );
    assert_eq!(
        product(all(), var("b"), &[("col", "a")], plain([&x, &y])).unwrap_err(),
        "a statement over two column variables that keeps one"
    );
}

fn scheduled(table: &Table) -> String {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let action = restrict(&table.collect()).unwrap();
    schedule(&action, &dataset, Limits::default())
        .unwrap()
        .to_string()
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

/// Of rows it is one step of the pass, and of columns a small frame.
#[test]
fn a_lookup_in_a_small_table_is_a_search_in_its_lists() {
    let dataset = dataset(&mut Choices::new(vec![1; 300]));
    let ht = Table::new(dataset.table.clone());
    let score = |key: &str| Named::lookup(ht.clone(), field(key), "score");
    let known = expr::Expr::apply("is_defined", [field("score")]);
    let product = expr::Expr::apply("*", [field("y"), field("by_pop")]);
    let mt = after(&[
        annotate(Axis::Rows, "score", score("gene")),
        annotate(Axis::Cols, "by_pop", score("pop")),
        keep(Axis::Rows, known),
        annotate(Axis::Rows, "x", Named::aggregate("sum", [product], None)),
    ]);
    let rows = "\
F0[row] = read R.{rid, AF, gene}[row], E.{y}[row][col]
F1[row] = read T.{name, score}[row]
F2.name[][row] = F1.name[row]    # materialize
F2.score[][row] = F1.score[row]
F2.at[][row] = row
F3 = F0 + at[row] = lookup(F0.gene[row], F2.name)
F4 = F3 + score[row] = F2.score[][F3.at[row]]
F5 = compact(F4, is_defined(score))    # with up
F6[col] = read C.{pop}[col]
F7.pop[][col] = F6.pop[col]    # materialize
F7.at[][col] = col
F8.at[][col] = lookup(F7.pop[][col], F2.name)    # materialize
F9 = F5 + a0[row] += sum((F5.y[row][col] * F2.score[][F8.at[][col]])) over col
F10 = F9 + score_2[row] = F2.score[][F9.at[row]]
F11.rid[row] = F10.rid[row]
F11.AF[row] = F10.AF[row]
F11.gene[row] = F10.gene[row]
F11.score[row] = F10.score_2[row]
F11.x[row] = F10.a0[row]
collect F11
";
    assert_eq!(scheduled(&mt.rows()), rows);

    // Nothing has entries, so the columns are the rows of a table, which is not made into lists.
    let cols = after(&[annotate(Axis::Cols, "score", score("pop"))]);
    let cols = scheduled(&cols.cols().unwrap());
    assert_eq!(cols.matches("materialize").count(), 1, "{cols}");
    assert!(cols.contains("at[col] = lookup(F0.pop[col]"), "{cols}");

    // The size is of the fields that are read: the key and the score.
    let bytes = 8 * 2 * dataset.coordinates(dataset.table.only_role().unwrap().1) as u64;
    let action = restrict(&mt.rows().collect()).unwrap();
    let within = |max_small| {
        let limits = Limits {
            max_small,
            ..Limits::default()
        };
        schedule(&action, &dataset, limits)
    };
    assert!(bytes > 0 && within(bytes).is_ok());
    let error = within(bytes - 1).unwrap_err().to_string();
    let form = "by another key than its rows are stored by is not built yet";
    assert!(error.ends_with(form), "{error}");
}

/// Every field that is needed of the table comes along with the first that is.
#[test]
fn a_lookup_in_a_large_table_is_one_join_of_rows_that_are_cut_alike() {
    let dataset = with_sites();
    let sites = Table::new(dataset.sites.clone());
    let site = |name: &str| Named::site(sites.clone(), vec![field("rid")], name);
    let known = expr::Expr::apply("is_defined", [field("depth")]);
    let product = expr::Expr::apply("*", [field("y"), field("depth")]);
    let methods = [
        annotate(Axis::Rows, "depth", site("depth")),
        keep(Axis::Rows, known),
        annotate(Axis::Rows, "x", Named::aggregate("sum", [product], None)),
        annotate(Axis::Rows, "alt", site("alt")),
    ];
    let action = restrict(&run(&methods, &dataset).rows().collect()).unwrap();
    let within = |partitions| {
        let limits = Limits {
            max_small: 0,
            partitions,
            ..Limits::default()
        };
        schedule(&action, &dataset, limits).unwrap().to_string()
    };
    let rows = "\
F0[row] = read R.{rid, AF, gene}[row], E.{y}[row][col]    # cut into 3 by rid
F1[row] = read S.{pos, alt, depth}[row]    # cut into 3 by pos
F2 = F0 + depth[row] = F1.depth[F0.rid[row]] else NA
        + alt[row] = F1.alt[F0.rid[row]] else NA
F3 = compact(F2, is_defined(depth))    # with up
F4 = F3 + a0[row] += sum((F3.y[row][col] * F3.depth[row])) over col
F5.rid[row] = F4.rid[row]
F5.AF[row] = F4.AF[row]
F5.gene[row] = F4.gene[row]
F5.depth[row] = F4.depth[row]
F5.x[row] = F4.a0[row]
F5.alt[row] = F4.alt[row]
collect F5
";
    assert_eq!(within(3), rows);
    assert_eq!(within(1).matches("# cut into 1 by").count(), 2);
}

/// A dataset whose dimensions are all in files with these first and last keys.
struct InFiles<'a>(&'a Dataset, Vec<[Value; 2]>);

impl Metadata for InFiles<'_> {
    fn coordinates(&self, dimension: &Dimension) -> usize {
        self.0.coordinates(dimension)
    }

    fn is_in_lists(&self, dimension: &Dimension) -> bool {
        self.0.is_in_lists(dimension)
    }

    fn bytes(&self, frame: &Frame, field: &Name) -> u64 {
        self.0.bytes(frame, field)
    }

    fn files(&self, _: &Dimension) -> Vec<[Vec<Value>; 2]> {
        let files = self.1.iter().cloned();
        files.map(|ends| ends.map(|end| vec![end])).collect()
    }

    fn strips(&self, frame: &Frame) -> Option<(Layout, usize)> {
        self.0.strips(frame)
    }
}

/// Files that start and end with these numbers, and one whose rows have none.
fn in_files<'a>(dataset: &'a Dataset, numbers: &[[i32; 2]]) -> InFiles<'a> {
    let numbers = numbers.iter().map(|ends| ends.map(Value::Int32));
    InFiles(dataset, numbers.chain([[Value::NA, Value::NA]]).collect())
}

/// Where the scans that are cut are.
fn cuts(action: &Action, files: &InFiles<'_>, partitions: usize) -> Vec<Cuts> {
    let limits = Limits {
        max_small: 0,
        partitions,
        ..Limits::default()
    };
    let action = schedule(action, files, limits).unwrap();
    let reads = action.frames().into_iter().map(|frame| match frame.kind() {
        ScheduledKind::Read { cuts, .. } => cuts.clone(),
        _ => None,
    });
    reads.flatten().collect()
}

/// A cut is never within a group, and never leaves fewer partitions than the files would.
#[test]
fn a_scan_is_cut_between_groups_by_its_key() {
    let dataset = with_sites();
    let grouped = |by: &[&str], before: &[Method]| {
        let by = by
            .iter()
            .map(|name| (format!("k_{name}").into(), field(name).into()));
        let n = Named::aggregate("mean", [field("DP")], None);
        let group = Method::GroupRows(by.collect(), vec![("n".into(), n)]);
        let methods = [before, &[group]].concat();
        restrict(&run(&methods, &dataset).rows().collect()).unwrap()
    };
    let apart = in_files(&dataset, &[[0, 1], [2, 3], [4, 5]]);
    let by_key = grouped(&["rid"], &[]);
    let cuts_at = |action: &Action, files: &InFiles<'_>, partitions| {
        let mut cuts = cuts(action, files, partitions);
        assert!(cuts.len() < 2);
        cuts.pop().map(|cuts| cuts.at.concat())
    };
    let these = |numbers: &[i32]| Some(numbers.iter().copied().map(Value::Int32).collect());
    assert_eq!(cuts_at(&by_key, &apart, 3), these(&[2, 4]));
    assert_eq!(cuts_at(&by_key, &apart, 2), these(&[4]));
    // The rows without a number are not a range of their own, which is one partition less than files.
    assert_eq!(cuts_at(&by_key, &apart, 4), None);
    // Rows with one number are in several files.
    let together = in_files(&dataset, &[[0, 0], [0, 0], [0, 5]]);
    assert_eq!(cuts_at(&by_key, &together, 3), None);
    assert_eq!(cuts_at(&by_key, &together, 1), these(&[]));

    // A filter leaves the rows in order, and another field divides the groups further.
    let known = keep(Axis::Rows, expr::Expr::apply("is_defined", [field("AF")]));
    let filtered = grouped(&["rid"], &[known]);
    assert_eq!(cuts_at(&filtered, &apart, 3), these(&[2, 4]));
    let divided = grouped(&["gene", "rid"], &[]);
    assert_eq!(cuts_at(&divided, &apart, 3), these(&[2, 4]));
    assert_eq!(cuts_at(&grouped(&["gene"], &[]), &apart, 3), None);
    // A computed value is not the key, whatever it is.
    let same = expr::Expr::apply("coalesce", [field("rid"), field("rid")]);
    let replaced = [annotate(Axis::Rows, "other", same)];
    assert_eq!(cuts_at(&grouped(&["other"], &replaced), &apart, 3), None);

    // Nor is one that has the name of the key.
    let row = dimension(&dataset.rows, "row");
    let rid = || expr::Expr::field("R", "rid");
    let other = expr::Expr::apply("coalesce", [rid(), rid()]);
    let renamed = statement(
        [("r", row)],
        vec![input("R", &dataset.rows, [("row", var("r"))])],
        at([("row", var("r"))]),
        [("rid", None, term([other]))],
    );
    let renamed = Frame::index(renamed).unwrap();
    let (_, members) = renamed.group(&["rid".into()], "to").unwrap();
    let count = statement(
        [("r", dimension(&members, "row"))],
        vec![input("M", &members, [("row", var("r"))])],
        at([("row", through("M", "to"))]),
        [("n", Some("count"), term([]))],
    );
    let count = Action::Collect(Frame::index(count).unwrap());
    assert_eq!(cuts_at(&count, &apart, 3), None);
}

/// Rows with one key are in one range, and those with none are not in a range of their own.
#[test]
fn a_cut_is_where_a_file_starts_with_another_key() {
    let dataset = with_sites();
    let sites = Table::new(dataset.sites.clone());
    let depth = Named::site(sites, vec![field("rid")], "depth");
    let methods = [annotate(Axis::Rows, "depth", depth)];
    let action = restrict(&run(&methods, &dataset).rows().collect()).unwrap();
    let numbers = [[0, 1], [2, 2], [2, 3], [3, 3], [4, 5], [6, 7]];
    let files = in_files(&dataset, &numbers);
    let cuts = |partitions| {
        let reads = cuts(&action, &files, partitions);
        assert_eq!(reads.len(), 2);
        assert_eq!(reads[0].at, reads[1].at);
        reads[0].at.concat()
    };
    assert_eq!(cuts(1), []);
    assert_eq!(cuts(2), [Value::Int32(4)]);
    for partitions in [4, 9] {
        assert_eq!(cuts(partitions), [2, 4, 6].map(Value::Int32));
    }
}

/// A table and a part of it are read as one, so its key counts once towards the limit.
#[test]
fn a_field_that_is_held_for_two_lookups_has_one_size() {
    let dataset = dataset(&mut Choices::new(vec![1; 300]));
    let known = expr::Expr::apply("is_defined", [expr::Expr::field(THIS, "score")]);
    let some = dataset.table.compact(&known, "up").unwrap();
    let gene = ["gene".into()];
    let one = dataset.rows.lookup(&gene, &dataset.table, "at").unwrap();
    let both = one.lookup(&gene, &some, "at_some").unwrap();
    let score = |input| term([expr::Expr::field(input, "score")]);
    let inputs = vec![
        input("A", &both, [("row", var("r"))]),
        input("T", &dataset.table, [("row", through("A", "at"))]),
        input("S", &some, [("row", through("A", "at_some"))]),
    ];
    let rows = [("r", dimension(&dataset.rows, "row"))];
    let outputs = [("x", None, score("T")), ("y", None, score("S"))];
    let found = statement(rows, inputs, at([("row", var("r"))]), outputs);
    let action = Action::Collect(Frame::index(found).unwrap());
    let bytes = 8 * 2 * dataset.coordinates(dataset.table.only_role().unwrap().1) as u64;
    let within = |max_small| {
        let limits = Limits {
            max_small,
            ..Limits::default()
        };
        schedule(&action, &dataset, limits).is_ok()
    };
    assert!(within(bytes) && !within(bytes - 1));
    assert!(check(&action, &dataset).unwrap());
}

/// The frame that is looked up in has one value for all, which is not found where no key is.
#[test]
fn what_is_the_same_in_a_whole_table_is_missing_where_nothing_is_found() {
    let dataset = dataset(&mut Choices::new(vec![5, 4]));
    let table = &dataset.table;
    let number = || dimension(table, "row");
    let read = |frame: &Frame| input("T", frame, [("row", var("t"))]);
    let count = [("n", Some("count"), term([]))];
    let count = statement([("t", number())], vec![read(table)], at([]), count);
    let count = Frame::index(count).unwrap();
    let copies = [
        ("name", None, term([expr::Expr::field("T", "name")])),
        ("n", None, term([expr::Expr::field("N", "n")])),
    ];
    let inputs = vec![read(table), input("N", &count, [])];
    let to = at([("row", var("t"))]);
    let counted = Frame::index(statement([("t", number())], inputs, to, copies)).unwrap();
    let asking = dataset
        .rows
        .lookup(&["gene".into()], &counted, "at")
        .unwrap();
    let inputs = vec![
        input("A", &asking, [("row", var("r"))]),
        input("T", &counted, [("row", through("A", "at"))]),
    ];
    let found = [("n", None, term([expr::Expr::field("T", "n")]))];
    let rows = [("r", dimension(&dataset.rows, "row"))];
    let found = statement(rows, inputs, at([("row", var("r"))]), found);
    let action = Action::Collect(Frame::index(found).unwrap());
    assert!(check(&action, &dataset).unwrap());
    let ModelField::Values(values) = &evaluate(&action, &dataset).fields["n"] else {
        panic!("it is a count")
    };
    assert!(values.contains(&Value::NA), "{values:?}");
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

/// `mt.group_rows_by(g=mt.gene).aggregate(..)`, and then methods on the groups.
#[test]
fn groups_are_a_relation_that_a_pass_goes_on_from() {
    let mean = |of: &str| Named::aggregate("mean", [field(of)], None);
    let called = expr::Expr::apply("is_defined", [field("GT")]);
    let called = Named::aggregate("count", [], Some(called));
    let known = expr::Expr::apply("is_defined", [field("g")]);
    let mt = after(&[
        annotate(Axis::Rows, "depth", mean("DP")),
        keep(
            Axis::Rows,
            expr::Expr::apply(">", [field("depth"), field("AF")]),
        ),
        Method::GroupRows(
            vec![("g".into(), field("gene").into())],
            vec![("dp".into(), mean("DP")), ("n".into(), called)],
        ),
        keep(Axis::Rows, known),
        annotate(Axis::Rows, "most", mean("n")),
        annotate(Axis::Cols, "all", mean("dp")),
    ]);
    // The rows are filtered by their entries, grouped and filtered again in one pass.
    let rows = "\
F0[row] = read R.{AF, gene}[row], E.{GT, DP}[row][col]
F1 = F0 + a0[row] += mean(F0.DP[row][col]) over col
F2 = compact(F1, (a0 > AF))    # with up
F3.g[F2.gene[row]] = F2.gene[row]
F3.a1[F2.gene[row]][col] += count()  weight is_defined(F2.GT[row][col])
F4 = compact(F3, is_defined(g))    # with up
F5 = F4 + a0[row] += mean(F4.a1[row][col]) over col
F6.g[row] = F5.g[row]
F6.most[row] = F5.a0[row]
collect F6
";
    assert_eq!(scheduled(&mt.rows()), rows);
    let cols = scheduled(&mt.cols().unwrap());
    let reduced = "\
F5.g[F4.gene[row]] = F4.gene[row]
F5.a0[F4.gene[row]][col] += mean(F4.DP[row][col])
F6 = compact(F5, is_defined(g))    # with up
F7.a0[][col] += mean(F6.a0[row][col]) over row    # materialize
";
    assert!(cols.contains(reduced), "{cols}");
}

/// These are what a pass calls the index field into the groups.
#[test]
fn groups_can_have_a_key_of_any_name() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    for name in ["at", "to_group"] {
        let key = vec![(name.into(), field("gene").into())];
        let n = Named::aggregate("count", [], None);
        let methods = [Method::GroupRows(key, vec![("n".into(), n)])];
        let action = restrict(&run(&methods, &dataset).rows().collect()).unwrap();
        assert!(check(&action, &dataset).unwrap(), "{name}");
    }
}

#[test]
fn a_form_of_groups_that_is_not_built_is_an_error_that_names_it() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let form = |action: Frame| {
        let action = Action::Collect(action);
        match schedule(&action, &dataset, Limits::default()) {
            Err(ScheduleError::NotBuilt { form, .. }) => form,
            other => panic!("{other:?}"),
        }
    };
    let (groups, members) = dataset.rows.group(&["gene".into()], "to").unwrap();
    let (rows, over) = (dimension(&dataset.rows, "row"), dimension(&groups, "row"));
    let member = |frame: &Frame| input("M", frame, [("row", var("r"))]);

    let back = statement(
        [("r", rows.clone())],
        vec![
            member(&members),
            input("G", &groups, [("row", through("M", "to"))]),
        ],
        at([("row", var("r"))]),
        [("x", None, term([expr::Expr::field("G", "gene")]))],
    );
    let back = Frame::index(back).unwrap();
    assert_eq!(
        form(back),
        "a gather that is not a filter's, a sort's or a lookup's in a table"
    );

    // A group may have none of the rows that are left.
    let keep = expr::Expr::apply("is_defined", [expr::Expr::field(THIS, "AF")]);
    let some = members.compact(&keep, "up").unwrap();
    let count = statement(
        [("r", dimension(&some, "row"))],
        vec![member(&some)],
        at([("row", through("M", "to"))]),
        [("x", Some("count"), term([]))],
    );
    assert_eq!(
        form(Frame::index(count).unwrap()),
        "writing through an index field, but for all rows to their groups"
    );

    let sorted = groups.sort(&["gene".into()], "up").unwrap();
    let copy = statement(
        [("r", dimension(&sorted, "row"))],
        vec![member(&sorted)],
        at([("row", var("r"))]),
        [("x", None, term([expr::Expr::field("M", "gene")]))],
    );
    assert_eq!(form(Frame::index(copy).unwrap()), "a sort of groups");

    let asking = groups.lookup(&["gene".into()], &groups, "at").unwrap();
    let copy = statement(
        [("g", over.clone())],
        vec![
            input("M", &asking, [("row", var("g"))]),
            input("G", &groups, [("row", through("M", "at"))]),
        ],
        at([("row", var("g"))]),
        [("x", None, term([expr::Expr::field("G", "gene")]))],
    );
    assert_eq!(form(Frame::index(copy).unwrap()), "a lookup in groups");
    let (_, to) = dataset.cols.group(&["pop".into()], "to").unwrap();
    let at_both = [("row", var("r")), ("col", var("c"))];
    let count = statement(
        [
            ("r", dimension(&dataset.rows, "row")),
            ("c", dimension(&dataset.cols, "col")),
        ],
        vec![
            input("E", &dataset.entries, at_both),
            input("C", &to, [("col", var("c"))]),
        ],
        at([("row", var("r")), ("col", through("C", "to"))]),
        [("x", Some("sum"), term([expr::Expr::field("E", "DP")]))],
    );
    let count = Frame::index(count).unwrap();
    assert_eq!(form(count), "groups of what is held as lists");

    let cases = expr::Expr::field(THIS, "is_case");
    let cases = dataset.cols.compact(&cases, "up").unwrap();
    let depths = |cols: &Frame, col: Subscript| {
        let inputs = vec![
            input("E", &dataset.entries, [("row", var("r")), ("col", col)]),
            input("C", cols, [("col", var("c"))]),
            member(&members),
        ];
        let frame = statement(
            [("r", rows.clone()), ("c", dimension(cols, "col"))],
            inputs,
            at([("row", through("M", "to"))]),
            [("x", Some("sum"), term([expr::Expr::field("E", "DP")]))],
        );
        Frame::index(frame).unwrap()
    };
    let (all, some) = (
        depths(&dataset.cols, var("c")),
        depths(&cases, through("C", "up")),
    );
    let both = statement(
        [("g", over)],
        vec![
            input("A", &all, [("row", var("g"))]),
            input("B", &some, [("row", var("g"))]),
        ],
        at([("row", var("g"))]),
        [
            ("all", None, term([expr::Expr::field("A", "x")])),
            ("some", None, term([expr::Expr::field("B", "x")])),
        ],
    );
    assert_eq!(
        form(Frame::index(both).unwrap()),
        "reductions by one Group at two sets of columns"
    );
}

#[test]
fn a_form_that_is_not_built_is_an_error_that_names_it() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let sorted = dataset.rows.sort(&["gene".into()], "up").unwrap();
    let error = schedule(&Action::Collect(sorted), &dataset, Limits::default()).unwrap_err();
    let expected = "(row).{rid, AF, gene, up}: returning an index field is not built yet";
    assert_eq!(error.to_string(), expected);
}

/// ```python
/// mt = hl.vds.to_dense_mt(vds)
/// mt = mt.annotate_rows(x = hl.agg.mean(mt.DP))
/// mt = mt.filter_rows(mt.x > mt.AF)
/// ```
#[test]
fn dense_calls_are_made_strip_by_strip() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, calls, reference) = dataset(choices).with_variants(choices);
    let mt = variant_dataset(&dataset, &calls, &reference)
        .to_dense_mt()
        .unwrap();
    let depth = Named::aggregate("mean", [field("DP")], None);
    let high = expr::Expr::apply(">", [field("x"), field("AF")]);
    let mt = run_on(
        &[annotate(Axis::Rows, "x", depth), keep(Axis::Rows, high)],
        mt,
    );
    let action = restrict(&mt.rows().collect()).unwrap();
    let scheduled = schedule(&action, &dataset, Limits::default()).unwrap();
    let expected = "\
F0[strip, row] = read R.{rid, AF, gene}[strip, row]    # cut into 3 by strip, with at
F1.rid[strip][row] = F0.rid[strip, row]
F1.AF[strip][row] = F0.AF[strip, row]
F1.gene[strip][row] = F0.gene[strip, row]
F1.at[strip][row] = F0.at[strip, row]
F1.at_rid[strip][row] = point(F0.rid[strip, row], genome)
F2[strip, col, row] = read V.{DP, present}[strip, col, row]    # cut into 3 by strip
F3[strip, col, genome] = read B.{DP, covered}[strip, col, genome]    # cut into 3 by strip
F4 = F1 + DP[strip][row, col] += first(F2.DP[strip, col, F1.at[strip][row]])  \
weight F2.present[strip, col, F1.at[strip][row]]
        + DP[strip][row, col] += first(F3.DP[strip, col, F1.at_rid[strip][row]])  \
weight F3.covered[strip, col, F1.at_rid[strip][row]]
        + exists[strip][row, col] += first(True)  \
weight F2.present[strip, col, F1.at[strip][row]]
        + exists[strip][row, col] += first(True)  \
weight F3.covered[strip, col, F1.at_rid[strip][row]]
F5.DP[F4.at[strip][row]][col] = F4.DP[strip][row, col]
F5.exists[F4.at[strip][row]][col] = F4.exists[strip][row, col]
F5.rid[F4.at[strip][row]] = F4.rid[strip][row]
F5.AF[F4.at[strip][row]] = F4.AF[strip][row]
F5.gene[F4.at[strip][row]] = F4.gene[strip][row]
F6 = F5 + a0[row] += mean(F5.DP[row][col]) over col  weight F5.exists[row][col]
F7 = compact(F6, (a0 > AF))    # with up
F8.rid[row] = F7.rid[row]
F8.AF[row] = F7.AF[row]
F8.gene[row] = F7.gene[row]
F8.x[row] = F7.a0[row]
collect F8
";
    assert_eq!(scheduled.to_string(), expected);
}

#[test]
fn a_scheduled_pipeline_on_dense_calls_means_the_same() {
    let share = Share::default();
    let programs = generated(700, |c| {
        let variants = dataset(c).with_variants(c);
        let methods = pipeline_on(c, Reference::dense(&variants.0, &variants.1));
        (variants, methods)
    });
    let config = ProptestConfig::with_cases(300);
    proptest!(config, |(
        ((dataset, calls, blocks), methods) in programs,
        partitions in 1..5_usize,
    )| {
        let mt = variant_dataset(&dataset, &calls, &blocks).to_dense_mt().unwrap();
        let mt = run_on(&methods, mt);
        for table in [mt.rows(), mt.cols().unwrap()] {
            let restricted = restrict(&table.collect()).unwrap();
            let limits = Limits { partitions, ..Limits::default() };
            share.count(check_within(&restricted, &dataset, limits)?);
        }
    });
    share.assert_above(90);
}
