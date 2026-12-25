//! The pass keeps the result of an action, and moves filters as far as the page says.

use proptest::prelude::*;

use crate::expr;
use crate::frames::{Action, Frame, THIS};
use crate::hail2::Axis;
use crate::model::{OnError, eval};
use crate::restrict::restrict;
use crate::testing::frames::{
    Dataset, at, dataset, dimension, grouping_action, input, statement, term, through, var,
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
            let action = grouping_action(c, &dataset);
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

/// The frames that a pipeline ending in `mt.rows()` computes, without what it only returns.
fn restricted(methods: &[Method]) -> String {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let action = run(methods, &dataset).rows().collect();
    let printed = restrict(&action).unwrap().to_string();
    let lines = printed.lines();
    let is_computed = |line: &&str| !line.contains(" = read ") && !line.contains("] = R.");
    let lines = lines.filter(is_computed);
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
F2 = compact(C, is_case)    # with up
F4.z[row, col] = (to_float64(E.DP[row, F2.up[col]]) / F2.w[col])
F5.a0[row] += mean(F4.z[row, col]) over col
F6.m[row] = F5.a0[row]
collect F6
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
F1 = compact(R, is_defined(AF))    # with up
F3.a0[row] += mean(E.DP[F1.up[row], col]) over col
F4.rid[row] = F1.rid[row]
F4.AF[row] = F1.AF[row]
F4.gene[row] = F1.gene[row]
F4.m[row] = F3.a0[row]
collect F4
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
F3.z[row, col] = (to_float64(E.DP[row, col]) / C.w[col])
F4.a0[row] += mean(F3.z[row, col]) over col
F5 = compact(C, is_case)    # with up
F6.a0[row] += mean(F3.z[row, F5.up[col]]) over col
F7.all[row] = F4.a0[row]
F7.m[row] = F6.a0[row]
collect F7
";
    assert_eq!(restricted(&methods), expected);
}

/// The filter by call rate is made from the call rate, so the gather of that stops there, and those
/// of the stored fields go through both filters.
#[test]
fn a_gather_stops_at_what_its_filter_was_computed_from() {
    let expected = "\
F1 = compact(C, (pop == \"EUR\"))    # with up
F3 = compact(R, (AF > 0.01))    # with up
F5.a0[row] += count() over col
F5.a1[row] += count() over col  weight is_defined(E.GT[F3.up[row], F1.up[col]])
F6.cr[row] = (if (F5.a0[row] == 0) then NA else (F5.a1[row] / F5.a0[row]))
F7 = compact(F6, (cr > 0.95))    # with up
F8.rid[row] = F3.rid[F7.up[row]]
F8.AF[row] = F3.AF[F7.up[row]]
F8.gene[row] = F3.gene[F7.up[row]]
F8.cr[row] = F7.cr[row]
collect F8
";
    assert_eq!(restricted(&tracer(0.01, 0.95)), expected);
}

/// Two filters may call their index fields the same, until one is made from what the other was.
#[test]
fn a_filter_can_move_to_a_frame_that_has_its_name() {
    let stored = dataset(&mut Choices::new(vec![4, 3]));
    let here = |name| expr::Expr::field(THIS, name);
    let first = stored.cols.compact(&here("is_case"), "up").unwrap();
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
    let second = second.compact(&here("x"), "up2").unwrap();
    let every = expr::Expr::Literal(HailType::Bool, Value::Bool(true));
    let third = second.compact(&every, "up").unwrap();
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
        printed.contains("E = read E of mt (col, row).{GT}\n"),
        "{printed}"
    );
    assert!(
        printed.contains("C = read C of mt (col).{pop}\n"),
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
    let first = copies.compact(&known("rid"), "up").unwrap();
    let second = first.compact(&known("x"), "up_2").unwrap();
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
    let kept = dataset.cols.compact(&every, "up").unwrap();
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
