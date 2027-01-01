//! The pass keeps the result of an action, and moves filters as far as the page says.

use proptest::prelude::*;

use crate::expr;
use crate::frames::{Action, Frame, THIS};
use crate::hail2::Axis;
use crate::model::{OnError, eval};
use crate::restrict::restrict;
use crate::testing::frames::{
    Dataset, action, at, dataset, dimension, input, statement, term, through, var,
};
use crate::testing::hail2::{Method, Named, annotate, field, keep, run, tracer};
use crate::testing::{Choices, generated};
use crate::types::{HailType, Name, Value};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    /// The suite of `hail2` has this law for its own actions.
    #[test]
    fn a_restricted_action_gives_the_same_result(
        (dataset, action) in generated(600, |c| {
            let dataset = dataset(c);
            let action = action(c, &dataset);
            (dataset, action)
        })
    ) {
        let read = |source: &_, frame: &_| dataset.read(source, frame);
        let restricted = restrict(&action).unwrap();
        let expected = eval(&action, &read, OnError::Raise).unwrap();
        let found = eval(&restricted, &read, OnError::Raise).unwrap();
        prop_assert_eq!(found, expected, "{}\n{}", action, restricted);
    }
}

fn mean(name: &str) -> Named {
    Named::aggregate("mean", [field(name)], None)
}

/// What a pipeline ending in `mt.rows()` computes, without what it reads.
fn restricted(methods: &[Method]) -> String {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let action = run(methods, &dataset).rows().collect();
    let printed = restrict(&action).unwrap().to_string();
    let (_, frames) = printed.split_once("\n\n").unwrap();
    let lines = frames.lines().filter(|line| !line.contains(" = read "));
    lines.map(|line| format!("{line}\n")).collect()
}

fn z() -> Method {
    let depth = expr::Expr::apply("to_float64", [field("DP")]);
    let ratio = expr::Expr::apply("/", [depth, field("w")]);
    annotate(Axis::Entries, "z", ratio)
}

#[test]
fn a_filter_of_columns_moves_below_a_map_of_the_entries() {
    let methods = [
        z(),
        keep(Axis::Cols, field("is_case")),
        annotate(Axis::Rows, "m", mean("z")),
    ];
    let expected = "\
C1 [col1] {+ up: -> col (1:1, ord)} = filter(C, is_case)
F [row, col1] = { z[r, c1] = to_float64(E.DP[r, C1.up[c1]]) / C1.w[c1] }
F1 [row] = { a0[r] <- mean(F.z[r, c1]) }
R1 = R + { m[r] = F1.a0[r] }
collect R1
";
    assert_eq!(restricted(&methods), expected);
}

#[test]
fn a_filter_of_rows_moves_below_a_reduction_over_the_columns() {
    let is_known = expr::Expr::apply("is_defined", [field("AF")]);
    let methods = [
        annotate(Axis::Rows, "m", mean("DP")),
        keep(Axis::Rows, is_known),
    ];
    let expected = "\
R1 [row1] {+ up: -> row (1:1, ord)} = filter(R, is_defined(AF))
F [row1] = { a0[r1] <- mean(E.DP[R1.up[r1], c]) }
R2 = R1.{rid, AF, gene} + { m[r1] = F.a0[r1] }
collect R2
";
    assert_eq!(restricted(&methods), expected);
}

#[test]
fn a_gather_stops_at_a_frame_with_another_reader() {
    let methods = [
        z(),
        annotate(Axis::Rows, "all", mean("z")),
        keep(Axis::Cols, field("is_case")),
        annotate(Axis::Rows, "m", mean("z")),
    ];
    let expected = "\
F [row, col] = { z[r, c] = to_float64(E.DP[r, c]) / C.w[c] }
F1 [row] = { a0[r] <- mean(F.z[r, c]) }
C1 [col1] {+ up: -> col (1:1, ord)} = filter(C, is_case)
F2 [row] = { a0[r] <- mean(F.z[r, C1.up[c1]]) }
R1 = R + {
  all[r] = F1.a0[r]
  m[r] = F2.a0[r]
}
collect R1
";
    assert_eq!(restricted(&methods), expected);
}

/// The filter by call rate is made from the call rate, so the gather of that stops there, and those
/// of the stored fields go through both filters.
#[test]
fn a_gather_stops_at_what_its_filter_was_computed_from() {
    let expected = "\
R1 [row1] {+ up: -> row (1:1, ord)} = filter(R, AF > 0.01)
C1 [col1] {+ up: -> col (1:1, ord)} = filter(C, pop == 'EUR')
F [row1] = {
  a0[r1] <- count()  over c1 in C1  for r1 in R1
  a1[r1] <- count()  where is_defined(E.GT[R1.up[r1], C1.up[c1]])
}
F1 [row1] = { cr[r1] = if F.a0[r1] == 0i64 then NA: float64 else F.a1[r1] / F.a0[r1] }
F2 [row2] {+ up: -> row1 (1:1, ord)} = filter(F1, cr > 0.95)
R2 [row2] = R1.{rid, AF, gene}[F2.up[r2]] + { cr[r2] = F2.cr[r2] }
collect R2
";
    assert_eq!(restricted(&tracer(0.01, 0.95)), expected);
}

/// Two filters may call their index fields the same, until one is made from what the other was.
#[test]
fn a_filter_can_move_to_a_frame_that_has_its_name() {
    let stored = dataset(&mut Choices::new(vec![4, 3]));
    let here = |name| expr::Expr::field(THIS, name);
    let first = stored.cols.filter(&here("is_case"), "up").unwrap();
    let cols = |frame| [("col", dimension(frame, "col"))];
    let copy = statement(
        cols(&first),
        vec![
            input("F", &first, [("col", var("col"))]),
            input("C", &stored.cols, [("col", through("F", "up"))]),
        ],
        at([("col", var("col"))]),
        [("x", None, term([expr::Expr::field("C", "is_case")]))],
    );
    let second = Frame::index(copy).unwrap();
    let second = second.filter(&here("x"), "up2").unwrap();
    let every = expr::Expr::Literal(HailType::Bool, Value::Bool(true));
    let third = second.filter(&every, "up").unwrap();
    let count = statement(
        cols(&third),
        vec![input("F", &third, [("col", var("col"))])],
        at([]),
        [("n", Some("count"), term([]))],
    );
    let action = Action::Collect(Frame::index(count).unwrap());
    let read = |source: &_, frame: &_| stored.read(source, frame);
    let evaluate = |action| eval(action, &read, OnError::Raise).unwrap();
    assert_eq!(evaluate(&restrict(&action).unwrap()), evaluate(&action));
}

#[test]
fn a_field_that_nothing_reads_is_not_read() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let action = run(&tracer(0.01, 0.95), &dataset).rows().collect();
    let printed = restrict(&action).unwrap().to_string();
    assert!(
        printed.contains("E [row, col] = read mt@1.E {GT}\n"),
        "{printed}"
    );
    assert!(
        printed.contains("C [col] = read mt@1.C {pop}\n"),
        "{printed}"
    );
}

fn assert_same_result(action: &Action, dataset: &Dataset) {
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    let evaluate = |action| eval(action, &read, OnError::Raise).unwrap();
    let restricted = restrict(action).unwrap();
    assert_eq!(
        evaluate(&restricted),
        evaluate(action),
        "{action}\n{restricted}"
    );
}

/// What a Lookup needs of filtered columns is copied, and here it is one field.
/// The lookup keeps the filters where they are until it is pruned. Then the first one moves to the rows,
/// where `x` is called `AF`, and the second one has to follow.
#[test]
fn filters_move_together_once_no_lookup_needs_their_key() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let row = || at([("row", var("r"))]);
    let copy = |from: &Frame, fields: [(&'static str, &str); 2]| {
        let outputs = fields.map(|(to, field)| (to, None, term([expr::Expr::field("F", field)])));
        let inputs = vec![input("F", from, [("row", var("r"))])];
        Frame::index(statement(
            [("r", dimension(from, "row"))],
            inputs,
            row(),
            outputs,
        ))
        .unwrap()
    };
    let known = |field| expr::Expr::apply("is_defined", [expr::Expr::field(THIS, field)]);
    let copies = copy(&dataset.rows, [("rid", "rid"), ("x", "AF")]);
    let first = copies.filter(&known("rid"), "up").unwrap();
    let second = first.filter(&known("x"), "up_2").unwrap();
    let asking = second.lookup(&["rid".into()], &second, "at").unwrap();
    let result = copy(&asking, [("rid", "rid"), ("x", "x")]);
    assert_same_result(&Action::Collect(result), &dataset);
}

#[test]
fn a_field_can_be_looked_up_twice() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let [pop, s] = ["pop", "s"].map(Name::from);
    let (pairs, _) = dataset.cols.group(&[pop, s.clone()], "to").unwrap();
    let every = expr::Expr::Literal(HailType::Bool, Value::Bool(true));
    let kept = dataset.cols.filter(&every, "up").unwrap();
    let found = kept.lookup(&[s.clone(), s], &pairs, "at").unwrap();
    let count = statement(
        [("c", dimension(&found, "col"))],
        vec![input("F", &found, [("col", var("c"))])],
        at([("col", through("F", "at"))]),
        [("n", Some("count"), term([]))],
    );
    assert_same_result(&Action::Collect(Frame::index(count).unwrap()), &dataset);
}

/// `x[r, t] = R.rid[r]` is defined for every `t` there is, and `NA` at a `t` that is not there.
#[test]
fn a_copy_that_is_read_where_a_lookup_finds_nothing_is_missing() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let (rows, table) = (&dataset.rows, &dataset.table);
    let r = || ("r", dimension(rows, "row"));
    let copy = statement(
        [r(), ("t", dimension(table, "row"))],
        vec![
            input("R", rows, [("row", var("r"))]),
            input("T", table, [("row", var("t"))]),
        ],
        at([("row", var("r")), ("t", var("t"))]),
        [("x", None, term([expr::Expr::field("R", "rid")]))],
    );
    let copy = Frame::index(copy).unwrap();
    let found = rows.lookup(&["gene".into()], table, "at").unwrap();
    let read = statement(
        [r()],
        vec![
            input("L", &found, [("row", var("r"))]),
            input("X", &copy, [("row", var("r")), ("t", through("L", "at"))]),
        ],
        at([("row", var("r"))]),
        [("x", None, term([expr::Expr::field("X", "x")]))],
    );
    assert_same_result(&Action::Collect(Frame::index(read).unwrap()), &dataset);
}

/// Once the pass has read through `F.at`, the count goes over one row for each row. It may not be
/// written as a count then, which has to say what it counts.
#[test]
fn a_count_that_comes_to_count_one_thing_is_written_as_a_sum() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let read = Action::Collect(dataset.rows.clone()).to_string();
    let (read, _) = read.rsplit_once("collect").unwrap();
    let program = "\
F [row] = { at[r]: -> row (1:1, onto, ord) = r  for r in R }
F1 [row] = { n[F.at[r]] <- count() }
collect F1
";
    let text = format!("{read}{program}");
    let action = Action::parse(&text, &dataset.stored()).unwrap_or_else(|e| panic!("{e}\n{text}"));
    let restricted = restrict(&action).unwrap();
    let expected = "F [row] = { n[r] <- sum(1i64)  for r in R }";
    assert!(restricted.to_string().contains(expected), "{restricted}");
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    let results = [&action, &restricted].map(|action| eval(action, &read, OnError::Raise).unwrap());
    assert_eq!(results[0], results[1]);
}
