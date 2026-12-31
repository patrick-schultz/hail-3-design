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
    Dataset, action, at, dataset, dimension, input, read_back_scheduled, same, statement, term,
    through, var, weighted, with_sites,
};
use crate::testing::hail2::{
    Method, Named, Reference, annotate, field, keep, pipeline, pipeline_on, run, run_on, tracer,
    variant_dataset,
};
use crate::testing::{generated, sparse};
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
    // What it prints is all of it.
    let again = read_back_scheduled(&scheduled, &dataset.stored_frames());
    let again = again.map_err(TestCaseError::fail)?.meaning().unwrap();
    let again = eval_in_blocks(&again, &read, &split, OnError::Raise).unwrap();
    prop_assert_eq!(again, found, "{}", scheduled);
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
E6 = E5 + { z[r1][c1] = coalesce((to_float64(E5.gt[r1][c1]) - E5.mean[r1]) / E5.sd[r1], 0.0) }
F1 [] = { z[][row: c1, col: c2] <- dot(E6.z[r1][c1], E6.z[r1][c2]) } in 1 task
E7 [row] = read mt@1.E {GT}[row][F.at[][col1]]
E8 = E7 + { gt[r][c1] = n_alt_alleles(E7.GT[r][c1]) }
E9 = E8 + {
  a0[r] <- sum(E8.gt[r][c1])
  a1[r] <- count()  where is_defined(E8.gt[r][c1])
}
E10 [row2 : kept] {+ up = coord} = filter(E9, (a0 > 0i64) & (a0 < 2i64 * a1))
@materialize
F2 [] = { called[] <- count()  over r2 in E10 }
F3 [] = { x[][row: c1, col: c2] = F1.z[][row: c1, col: c2] / (to_float64(F2.called[]) / 2.0) }
collect F3"
    );
    // Each of several workers adds up a part of the rows.
    let limits = Limits {
        workers: 6,
        ..Limits::default()
    };
    let on_workers = schedule(&action, &dataset, limits).unwrap().to_string();
    assert!(on_workers.contains("} in 6 tasks\n"), "{on_workers}");
    // A task may hold no more than this. What is after the product is done to each tile of it.
    let in_blocks = scheduled(3 * 3 * 8 - 1).unwrap().to_string();
    let grids = "\
grids:
  row1 = (st, r) by blocks(256 per partition)
  col1 = (cb, c) by blocks(4096)
";
    assert!(in_blocks.contains(grids), "{in_blocks}");
    let product = in_blocks
        .lines()
        .skip_while(|line| !line.contains("coalesce"));
    let product = product.take_while(|line| !line.contains("read"));
    let product: Vec<&str> = product.skip(1).collect();
    assert_eq!(
        product.join("\n"),
        "\
@materialize
E7 [st, cb] = { z[st, cb][r, c] = E6.z[(st, r)][(cb, c)] }
B [cb] {i} = numbers(cb)
F1 [row_cb: cb, col_cb: cb] = {
  z[row_cb: cb, col_cb: cb2][row: c, col: c2] <- dot(E7.z[st, cb][r, c], E7.z[st, cb2][r, c2])  where B.i[cb] <= B.i[cb2]  fill 0.0
} boxes (cb: 4, cb2: 4, st: 64)
F2 [row_cb: cb, col_cb: cb] = {
  z[row_cb: cb, col_cb: cb2][row: c, col: c2] = if B.i[cb] <= B.i[cb2] then F1.z[row_cb: cb, col_cb: cb2][row: c, col: c2] else F1.z[row_cb: cb2, col_cb: cb][row: c2, col: c]
}"
    );
    let result = "
F4 [row_cb: cb, col_cb: cb] = {
  x[row_cb: cb, col_cb: cb2][row: c, col: c2] = F2.z[row_cb: cb, col_cb: cb2][row: c, col: c2] / (to_float64(F3.called[]) / 2.0)
}
collect F4";
    assert!(in_blocks.trim_end().ends_with(result), "{in_blocks}");
}

/// `dot` commutes, so the one along the first variable can be put first. One that is along both cannot.
#[test]
fn a_product_is_of_the_columns_with_themselves() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let case = expr::Expr::field(THIS, "is_case");
    let cases = dataset.cols.filter(&case, "up").unwrap();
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
        let mut bodies = bodies.into_iter();
        let k = ("k", Some("dot"), bodies.next().expect("at least one"));
        let mut dots = statement(vars, inputs, to.collect(), [k]);
        for body in bodies {
            let mut other = dots.outputs[0].clone();
            other.name = "l".into();
            other.lines[0].value = body;
            dots.outputs.push(other);
        }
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
    let line = "k[][row: c, col: c2] <- dot(to_float64(E.DP[r][c]), to_float64(E.DP[r][c2])) } in 1 task\n";
    assert!(found.contains(line), "{found}");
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
            .skip_while(|line| !line.contains("to_float64"))
            .take_while(|line| !line.contains("numbers(") && !line.contains("dot("));
        lines.map(String::from).collect::<Vec<_>>()
    };
    let computed = [
        "F [row] = { x0[r][c] = to_float64(E.DP[r][c]) }",
        "@materialize",
        "F1 [st, cb] = { x0[st, cb][r, c] = F.x0[(st, r)][(cb, c)] }",
    ];
    assert_eq!(stored([&x, &y]), computed);
    let twice = expr::Expr::apply("+", [y.clone(), y.clone()]);
    let computed = [
        "  x0[r][c] = to_float64(E.DP[r][c])",
        "  x1[r][c] = to_float64(E.DP[r][c]) + to_float64(E.DP[r][c])",
        "}",
        "@materialize",
        "F1 [st, cb] = {",
        "  x0[st, cb][r, c] = F.x0[(st, r)][(cb, c)]",
        "  x1[st, cb][r, c] = F.x1[(st, r)][(cb, c)]",
        "}",
    ];
    assert_eq!(stored([&x, &twice]), computed);
    // Half of a product is computed only if it is of one thing with itself.
    let is_half = |args| of(plain(args)).unwrap().contains("  fill 0.0");
    assert!(is_half([&x, &y]) && !is_half([&x, &twice]));
    // One set of boxes computes all of the products of a pass, so that has to be true for each.
    let twice_y = expr::Expr::apply("+", [y.clone(), y.clone()]);
    let twice_x = expr::Expr::apply("+", [x.clone(), x.clone()]);
    let is_half = |bodies: Vec<_>| {
        let found = products(all(), var("b"), &both, bodies).unwrap();
        assert_eq!(found.matches("dot(").count(), 2, "{found}");
        found.contains("  fill 0.0")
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
dims:
  col : unkeyed
  row : key(rid)

C [col] = read mt@1.C {s, pop, is_case, w}[col]
C1 [col1 : kept] {+ up = coord} = filter(C, pop == 'EUR')
@materialize
C2 [][col1] = C1.{s, pop, is_case, w}[c1] + { at[][c1]: -> col (1:1, ord) = C1.up[c1] }
F [row] = read mt@1.R {AF}[row], mt@1.E {GT, DP}[row][C2.at[][col1]]
F1 [row1 : kept] {+ up = coord} = filter(F, AF > 0.01)
F2 = F1 + {
  a0[r1] <- count()  over c1 in F1.GT[r1][c1]
  a1[r1] <- count()  where is_defined(F1.GT[r1][c1])
}
F3 = F2 + { cr[r1] = if F2.a0[r1] == 0i64 then NA: float64 else F2.a1[r1] / F2.a0[r1] }
F4 [row2 : kept] {+ up_2 = coord} = filter(F3, cr > 0.95)
@materialize
F5 [] = { a0[][c1] <- mean(F4.DP[r2][c1]) }
C3 [col1] = C2.{s, pop, is_case, w}[][c1] + { dp[c1] = F5.a0[][c1] }
collect C3
";
    assert_eq!(scheduled(&mt.cols().unwrap()), cols);
    let rows = "\
dims:
  col : unkeyed
  row : key(rid)

C [col] = read mt@1.C {pop}[col]
C1 [col1 : kept] {+ up = coord} = filter(C, pop == 'EUR')
@materialize
F [] = { at[][c1]: -> col (1:1, ord) = C1.up[c1] }
F1 [row] = read mt@1.R {rid, AF, gene}[row], mt@1.E {GT}[row][F.at[][col1]]
F2 [row1 : kept] {+ up = coord} = filter(F1, AF > 0.01)
F3 = F2 + {
  a0[r1] <- count()  over c1 in F2.GT[r1][c1]
  a1[r1] <- count()  where is_defined(F2.GT[r1][c1])
}
F4 = F3 + { cr[r1] = if F3.a0[r1] == 0i64 then NA: float64 else F3.a1[r1] / F3.a0[r1] }
F5 [row2 : kept] {+ up_2 = coord} = filter(F4, cr > 0.95)
F6 [row2 : kept] = F5.{rid, AF, gene, cr}[r2]
collect F6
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
dims:
  col : unkeyed
  row : key(rid)

C [col] = read mt@1.C {pop, s, is_case, w}[col]
@materialize
C1 [][col] = C.{pop, s, is_case, w}[c] + { at[][c]: -> col (1:1, onto, ord) = c }
E [row] = read mt@1.E {DP}[row][col]
@materialize
F [] = { a0[][c] <- mean(E.DP[r][c]) }
C2 [col] = C1.{s, pop, is_case, w}[][c] + { a0[c] = F.a0[][c] }
C3 [col1 : key*(pop, s)] {+ up: -> col (1:1, onto)} = sort(C2, pop, s)
@materialize
C4 [][col1] = C3.{s, pop, is_case, w, a0}[c1] + { at[][c1]: -> col (1:1, onto) = C3.up[c1] }
C5 [col1] = C4.{s, pop, is_case, w}[][c1] + { dp[c1] = C4.a0[][c1] }
collect C5
";
    assert_eq!(scheduled(&mt.cols().unwrap()), cols);
    // Nothing has the entries in lists, so the columns are the rows of a table.
    let alone = after(&[Method::KeyColsBy(vec!["s".into()])]);
    let cols = "\
dims:
  col : unkeyed

C [col] = read mt@1.C {s, pop, is_case, w}[col]
C1 [col1 : key*(s)] {+ up: -> col (1:1, onto)} = sort(C, s)
C2 [col1] = C1.{s, pop, is_case, w}[c1]
collect C2
";
    assert_eq!(scheduled(&alone.cols().unwrap()), cols);
}

fn mean(name: &str) -> Named {
    Named::aggregate("mean", [field(name)], None)
}

fn passes(methods: &[Method]) -> usize {
    let printed = scheduled(&after(methods).cols().unwrap());
    printed.matches("mt@1.E {").count()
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
dims:
  row : key(rid)
  col : unkeyed

F [row] = read mt@1.R {rid, AF, gene}[row], mt@1.E {DP, y}[row][col]
F1 = F + { a0[r] <- mean(F.DP[r][c]) }
C [col] = read mt@1.C {pop, is_case}[col]
C1 [col1 : kept] {+ up = coord} = filter(C, is_case)
@materialize
C2 [][col1] = C1.{pop}[c1] + { at[][c1]: -> col (1:1, ord) = C1.up[c1] }
F2 = F1 + { z[r][col_2: c1] = F1.y[r][C2.at[][c1]] - F1.a0[r] }
F3 = F2 + { a0_2[r] <- mean(F2.z[r][c1]) }
C3 [col1] = C2.{pop, at}[][c1]
C4 [col2 : kept] {+ up = coord} = filter(C3, is_defined(pop))
@materialize
C5 [][col2] = C4.{at}[c2] + { at_2[][c2]: -> col1 (1:1, ord) = C4.up[c2] }
F4 = F3 + { a0_3[r] <- mean(F3.z[r][C5.at_2[][c2]]) }
F5 [row] = F4.{rid, AF, gene}[r] + {
  all[r] = F4.a0[r]
  cases[r] = F4.a0_2[r]
  both[r] = F4.a0_3[r]
}
collect F5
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
dims:
  row  : key(rid)
  col  : unkeyed
  row1 : key(name)

F [row] = read mt@1.R {rid, AF, gene}[row], mt@1.E {y}[row][col]
T [row1] = read ht@1.T {name, score}[row1]
@materialize
T1 [][row1] = T.{name, score}[r1] + { at[][r1]: -> row1 (1:1, onto, ord) = r1 }
F1 = F + { at[r]: ->? row1 = lookup(F.gene[r] in T1.name) }
F2 = F1 + { score[r] = T1.score[][F1.at[r]] }
F3 [row2 : kept] {+ up = coord} = filter(F2, is_defined(score))
C [col] = read mt@1.C {pop}[col]
@materialize
C1 [][col] = C.{pop}[c] + { at[][c]: -> col (1:1, onto, ord) = c }
@materialize
F4 [] = { at[][c]: ->? row1 = lookup(C1.pop[][c] in T1.name) }
F5 = F3 + { a0[r2] <- sum(F3.y[r2][c] * T1.score[][F4.at[][c]]) }
F6 = F5 + { score_2[r2] = T1.score[][F5.at[r2]] }
F7 [row2 : kept] = F6.{rid, AF, gene}[r2] + {
  score[r2] = F6.score_2[r2]
  x[r2] = F6.a0[r2]
}
collect F7
";
    assert_eq!(scheduled(&mt.rows()), rows);

    // Nothing has entries, so the columns are the rows of a table, which is not made into lists.
    let cols = after(&[annotate(Axis::Cols, "score", score("pop"))]);
    let cols = scheduled(&cols.cols().unwrap());
    assert_eq!(cols.matches("@materialize").count(), 1, "{cols}");
    assert!(cols.contains("= lookup(C.pop[c] in T1.name)"), "{cols}");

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
dims:
  row  : key(rid)
  col  : unkeyed
  row1 : key(pos)

F [row] = read mt@1.R {rid, AF, gene}[row], mt@1.E {y}[row][col]  cut by rid at [4, 7]
S [row1] = read sites@1.S {pos, alt, depth}[row1]  cut by pos at [4, 7]
F1 = F + {
  depth[r] = (S.depth[pos = F.rid[r]] else NA)
  alt[r] = (S.alt[pos = F.rid[r]] else NA)
}
F2 [row2 : kept] {+ up = coord} = filter(F1, is_defined(depth))
F3 = F2 + { a0[r2] <- sum(F2.y[r2][c] * F2.depth[r2]) }
F4 [row2 : kept] = F3.{rid, AF, gene, depth}[r2] + {
  x[r2] = F3.a0[r2]
  alt[r2] = F3.alt[r2]
}
collect F4
";
    assert_eq!(within(3), rows);
    assert_eq!(within(1).matches(" at []\n").count(), 2);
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

    fn listing(&self, dimension: &Dimension) -> Frame {
        self.0.listing(dimension)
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
    let some = dataset.table.filter(&known, "up").unwrap();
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
    let kept = Frame::index(copy).unwrap().filter(&keep, "up").unwrap();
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
dims:
  row : key(rid)
  col : unkeyed

F [row] = read mt@1.R {AF, gene}[row], mt@1.E {GT, DP}[row][col]
F1 = F + { a0[r] <- mean(F.DP[r][c]) }
F2 [row1 : kept] {+ up = coord} = filter(F1, a0 > AF)
G [row2 : key(g)] = { a1[g = F2.gene[r1]][c] <- count()  where is_defined(F2.GT[r1][c]) }
G1 [row3 : key(g)] {+ up = coord} = filter(G, is_defined(g))
G2 = G1 + { a0[r3] <- mean(G1.a1[r3][c]) }
G3 [row3 : key(g)] = G2.{g}[r3] + { most[r3] = G2.a0[r3] }
collect G3
";
    assert_eq!(scheduled(&mt.rows()), rows);
    let cols = scheduled(&mt.cols().unwrap());
    let reduced = "\
G [row2 : key(g)] = { a0[g = F2.gene[r1]][c] <- mean(F2.DP[r1][c]) }
G1 [row3 : key(g)] {+ up = coord} = filter(G, is_defined(g))
@materialize
F3 [] = { a0[][c] <- mean(G1.a0[r3][c]) }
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
    let some = members.filter(&keep, "up").unwrap();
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
    let cases = dataset.cols.filter(&cases, "up").unwrap();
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
    let expected = "[row] {rid, AF, gene, up}: returning an index field is not built yet";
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
dims:
  row    : key(rid)
  genome : continuous(chr1, 1..6)
  col    : unkeyed
grids:
  row    = (strip, r) by mt@1.strips
  genome = (strip, p) by mt@1.strips

R [strip, r : row] = read mt@1.R {rid, AF, gene}  cut by strip at [1, 2]
R1 [strip][r : row] = R.{rid, AF, gene}[strip, r] + { at_rid[strip][r]: ->? genome (1:1, ord) = point(R.rid[strip, r] in genome) }
V [strip, col] = read mt@1.V {DP[sparse r : row] fill NA, present[sparse r : row] = True fill False}  cut by strip at [1, 2]
B [strip, col] = read mt@1.B {DP[sparse p : run] fill NA, covered[sparse p : run] = True fill False}  cut by strip at [1, 2]
R2 = R1 + {
  DP[strip][r, c] <- first(V.DP[strip, c][r])  where V.present[strip, c][r]
  exists[strip][r, c] <- first(True)  where V.present[strip, c][r]

  DP[strip][r, c] <- first(B.DP[strip, c][R1.at_rid[strip][r]])  where B.covered[strip, c][R1.at_rid[strip][r]]
  exists[strip][r, c] <- first(True)  where B.covered[strip, c][R1.at_rid[strip][r]]
}
F [row] = {
  DP[(strip, r)][c] = R2.DP[strip][r, c]
  exists[(strip, r)][c] = R2.exists[strip][r, c]
  rid[(strip, r)] = R2.rid[strip][r]
  AF[(strip, r)] = R2.AF[strip][r]
  gene[(strip, r)] = R2.gene[strip][r]
}
F1 = F + { a0[r] <- mean(F.DP[r][c])  where F.exists[r][c] }
F2 [row1 : kept] {+ up = coord} = filter(F1, a0 > AF)
F3 [row1 : kept] = F2.{rid, AF, gene}[r1] + { x[r1] = F2.a0[r1] }
collect F3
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

fn sparse_action(dataset: &Dataset, program: &str) -> Action {
    let names = ["mt@1.R", "mt@1.C", "mt@1.V", "mt@1.B", "exons@1.X"];
    let text = sparse::over(dataset, program, names);
    let action = Action::parse(&text, &dataset.stored());
    restrict(&action.unwrap_or_else(|error| panic!("{error}\n{text}"))).unwrap()
}

#[test]
fn entries_that_stay_sparse_have_a_pass_for_the_rows_and_one_for_the_columns() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, _) = dataset(choices)
        .with_variants(choices)
        .0
        .with_alleles(choices);
    let action = sparse_action(&dataset, sparse::SAMPLE_QC);
    let scheduled = schedule(&action, &dataset, Limits::default()).unwrap();
    let expected = "\
dims:
  col    : unkeyed
  row    : key(rid)
  genome : continuous(chr1, 1..6)
grids:
  row    = (strip, r) by mt@1.strips
  genome = (strip, p) by mt@1.strips

C [col] = read mt@1.C {s}[col]
V [strip, col] = read mt@1.V {LGT[sparse r : row] fill NA, LA[sparse r : row] fill NA, DP[sparse r : row] fill NA}  cut by strip at [1, 2]
V1 = V + { GT[strip, c][sparse r : row] = lgt_to_gt(V.LGT[strip, c][r], V.LA[strip, c][r])  fill NA }
R [strip, r : row] = read mt@1.R {alleles}  cut by strip at [1, 2]
F [strip] = { kinds[strip][r : row] = allele_kinds(R.alleles[strip, r]) }
F1 = F + { ac[strip][r] <- allele_counts(V1.GT[strip, c][r]) }
F2 [col] = {
  deep[c] <- count()  where V1.DP[strip, c][r] >= 3  fill 0i64
  n_het[c] <- count()  where is_het(V1.GT[strip, c][r])  fill 0i64
  n_singleton[c] <- sum(n_singletons(V1.GT[strip, c][r], F1.ac[strip][r]))  fill 0i64
  n_transition[c] <- sum(n_of_kind(V1.GT[strip, c][r], F1.kinds[strip][r], 'ti'))  fill 0i64
}
B [strip, col] = read mt@1.B {DP[sparse p : run] fill NA}  cut by strip at [1, 2]
F3 [col] = { deep[c] <- count()  where B.DP[strip, c][p] >= 3  weight bp(p)  fill 0i64 }
C1 = C + {
  n_het[c] = (F2.n_het[c] else 0i64)
  n_singleton[c] = (F2.n_singleton[c] else 0i64)
  n_transition[c] = (F2.n_transition[c] else 0i64)
  deep[c] = (F2.deep[c] else 0i64) + (F3.deep[c] else 0i64)
}
C2 [col] = C1.{s, deep, n_het, n_singleton, n_transition}[c]
collect C2
";
    assert_eq!(scheduled.to_string(), expected);
}

/// One pass for all of them is not built. Over the calls and over the reference data, each has a pass of its own.
#[test]
fn lines_over_different_variables_have_a_pass_each_or_are_an_error() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, ..) = dataset(choices).with_variants(choices);
    let form = |program: &str| {
        let action = sparse_action(&dataset, program);
        match schedule(&action, &dataset, Limits::default()) {
            Err(ScheduleError::NotBuilt { form, .. }) => Some(form),
            Err(error) => panic!("{error}\n{program}"),
            Ok(_) => {
                assert!(check(&action, &dataset).unwrap());
                None
            }
        }
    };
    let over_both = |[one, other]: [&str; 2]| {
        format!(
            "\
V [row, col] = read {{V}} {{DP}}
B [genome, col] = read {{B}} {{DP}}
F [col] = {{
  {one}[c] <- count()  where V.DP[r, c] >= 3
  {other}[c] <- count()  where B.DP[p, c] >= 3  weight bp(p)
}}
collect F
"
        )
    };
    assert_eq!(form(&over_both(["calls", "blocks"])), None);
    let several = form(&over_both(["deep", "deep"]));
    assert_eq!(several, Some("a field that several lines write"));
    let map_and_sum = "\
E [row, col] = read mt@1.E {DP}
R [row] = read {R} {AF}
F [row] = {
  AF[r] = R.AF[r]
  dp[r] <- sum(E.DP[r, c])
}
collect F
";
    let differ = form(map_and_sum);
    assert_eq!(differ, Some("lines over different variables"));
}

#[test]
fn blocks_are_reduced_to_intervals_strip_by_strip() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, _) = dataset(choices)
        .with_variants(choices)
        .0
        .with_intervals(choices);
    let action = sparse_action(&dataset, sparse::INTERVAL_COVERAGE);
    let scheduled = schedule(&action, &dataset, Limits::default()).unwrap();
    let expected = "\
dims:
  exon   : key(start, end)
  genome : continuous(chr1, 1..6)
  col    : unkeyed
grids:
  genome = (strip, p) by mt@1.strips

X [exon] = read exons@1.X {start, end}[exon]
Genome [genome] {locus} = points(genome)
X1 [exon] = read exons@1.X {start, end}[exon]
@materialize
X2 [][exon] = X1.{start, end}[e]
@materialize
F [] = {
  x_of[][sparse p : run]: ->? exon (ord) = lookup(Genome.locus[p] in (X2.start, X2.end), contains)  fill NA
}
B [strip, col] = read mt@1.B {DP[sparse p : run] fill NA}  cut by strip at [1, 2]
F1 [strip, exon] = {
  sum_dp[strip, F.x_of[][p]][c] <- sum(B.DP[strip, c][p])  weight bp(p)  fill 0i64
  deep[strip, F.x_of[][p]][c] <- count()  where B.DP[strip, c][p] >= 3  weight bp(p)  fill 0i64
}
F2 [exon] = {
  sum_dp[e][c] <- sum(F1.sum_dp[strip, e][c])  fill 0i64
  deep[e][c] <- sum(F1.deep[strip, e][c])  fill 0i64
}
X3 = X + {
  sum_dp[e][c] = (F2.sum_dp[e][c] else 0i64)
  deep[e][c] = (F2.deep[e][c] else 0i64)
  mean_dp[e][c] = (F2.sum_dp[e][c] else 0i64) / to_int64(X.end[e] - X.start[e])
  part_deep[e][c] = (F2.deep[e][c] else 0i64) / to_int64(X.end[e] - X.start[e])
}
X4 [exon][col] = X3.{sum_dp, deep, mean_dp, part_deep}[e][c]
collect X4
";
    assert_eq!(scheduled.to_string(), expected);
}

#[test]
fn a_form_of_intervals_that_is_not_built_is_an_error_that_names_it() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, _) = dataset(choices)
        .with_variants(choices)
        .0
        .with_intervals(choices);
    let over_blocks = |lines: &str| {
        format!(
            "\
Genome [genome] {{locus}} = points(genome)
X [exon] = read {{X}} {{start, end, name}}
G [genome] {{+ x_of: ->? exon (ord)}} = lookup(Genome.{{locus}} in X, contains)
B [genome, col] = read {{B}} {{DP}}
{lines}
collect F
"
        )
    };
    let programs = [
        (
            over_blocks("F [exon, col] = { m[G.x_of[p], c] <- mean(B.DP[p, c])  weight bp(p) }"),
            "the results of this aggregator, which cannot be added up",
        ),
        (
            over_blocks("F [exon] = { m[G.x_of[p]] <- sum(B.DP[p, c])  weight bp(p) }"),
            "writing through an index field, of entries that stay sparse",
        ),
        (
            "\
R [row] = read {R} {rid}
X [exon] = read {X} {start, end}
Genome [genome] {locus} = points(genome)
R1 [row] {+ at: ->? exon (ord)} = lookup(R.{rid} in X, contains)
V [row, col] = read {V} {DP}
F [exon, col] = { n[R1.at[r], c] <- sum(V.DP[r, c]) }
collect F
"
            .into(),
            "entries that stay sparse next to a frame over something else",
        ),
    ];
    for (program, expected) in programs {
        let action = sparse_action(&dataset, &program);
        let error = schedule(&action, &dataset, Limits::default()).unwrap_err();
        let ScheduleError::NotBuilt { form, .. } = error else {
            panic!("{error}\n{program}")
        };
        assert_eq!(form, expected, "{program}");
    }
    let action = sparse_action(&dataset, sparse::INTERVAL_COVERAGE);
    let limits = Limits {
        max_small: 0,
        ..Limits::default()
    };
    let error = schedule(&action, &dataset, limits).unwrap_err();
    let form = "what contains a point, in a table that is not small is not built yet";
    assert!(error.to_string().ends_with(form), "{error}");
}

#[test]
fn a_scheduled_program_on_intervals_means_the_same() {
    let share = Share::default();
    let programs = generated(1200, |c| {
        let (dataset, _) = dataset(c).with_variants(c).0.with_intervals(c);
        let program = sparse::coverage(c);
        (dataset, program)
    });
    let config = ProptestConfig::with_cases(300);
    proptest!(config, |((dataset, program) in programs, partitions in 1..5_usize)| {
        let action = sparse_action(&dataset, &program);
        let limits = Limits { partitions, ..Limits::default() };
        share.count(check_within(&action, &dataset, limits)?);
    });
    share.assert_above(90);
}

#[test]
fn a_scheduled_program_on_sparse_entries_means_the_same() {
    let share = Share::default();
    let programs = generated(1200, |c| {
        let (dataset, _) = dataset(c).with_variants(c).0.with_alleles(c);
        let program = sparse::program(c);
        (dataset, program)
    });
    let config = ProptestConfig::with_cases(500);
    proptest!(config, |((dataset, program) in programs, partitions in 1..5_usize)| {
        let action = sparse_action(&dataset, &program);
        let limits = Limits { partitions, ..Limits::default() };
        share.count(check_within(&action, &dataset, limits)?);
    });
    share.assert_above(99);
}
