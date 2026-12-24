//! What a scheduled frame may be made of, and how a scheduled action prints.

use proptest::prelude::*;

use crate::expr::{Expr, FieldRef, TypeError};
use crate::frames::{
    Body, FrameError, Places, ReadPart, Scheduled, ScheduledAction, ScheduledStatement, Subscript,
    THIS,
};
use crate::layout::{Coord, Stored};
use crate::model::{OnError, eval};
use crate::testing::frames::{Dataset, dataset, term};
use crate::testing::scheduled::{output, read_at, scheduled_action, statement, tracer};
use crate::testing::{Choices, generated};

/// `C.{s, w, is_case}[col]`, the cases among them, and those as lists.
struct Columns {
    all: Scheduled,
    cases: Scheduled,
    lists: Scheduled,
}

fn stored() -> Dataset {
    dataset(&mut Choices::new(vec![4, 3]))
}

fn columns(dataset: &Dataset) -> Columns {
    let part = ReadPart {
        frame: dataset.cols.clone(),
        fields: vec!["s".into(), "w".into(), "is_case".into()],
        nested: vec![],
    };
    let all = Scheduled::read(&["col"], vec![part]).unwrap();
    let cases = all.compact(&Expr::field(THIS, "is_case"), "up").unwrap();
    let lists = Scheduled::statement(lists_of(&cases)).unwrap();
    Columns { all, cases, lists }
}

/// `K.w[][c] = C.w[c]` and `K.up[][c] = C.up[c]`
fn lists_of(cases: &Scheduled) -> ScheduledStatement<Expr> {
    let up = Body::Index(Subscript::Through(FieldRef::new("C", "up")));
    let outputs = vec![
        output("w", [("col", "c")], None, term([Expr::field("C", "w")])),
        output("up", [("col", "c")], None, up),
    ];
    statement(
        None,
        ["c"],
        vec![read_at("C", cases, [("col", "c")])],
        [],
        outputs,
    )
}

fn entries(dataset: &Dataset, places: Places) -> Result<Scheduled, FrameError> {
    let rows = ReadPart {
        frame: dataset.rows.clone(),
        fields: vec!["AF".into()],
        nested: vec![],
    };
    let entries = ReadPart {
        frame: dataset.entries.clone(),
        fields: vec!["DP".into()],
        nested: vec![("col".into(), places)],
    };
    Scheduled::read(&["row"], vec![rows, entries])
}

#[test]
fn a_filter_keeps_the_numbers_of_its_coordinates_and_a_list_counts_from_0() {
    let dataset = stored();
    let Columns { all, cases, lists } = columns(&dataset);
    assert_eq!(all.top()[0].coord, Coord::Position);
    assert_eq!(cases.top()[0].coord, Coord::Kept);
    // So its index field is the coordinate itself, and takes no column.
    assert_eq!(cases.field("up").unwrap().stored, Stored::Coordinate);
    assert_eq!(lists.field("up").unwrap().stored, Stored::Column);

    let both = |cases: &Scheduled| {
        let inputs = vec![
            read_at("C", cases, [("col", "c")]),
            read_at("K", &lists, [("col", "c")]),
        ];
        let sum = Expr::apply("+", [Expr::field("C", "w"), Expr::field("K", "w")]);
        let outputs = vec![output("x", [], None, term([sum]))];
        Scheduled::statement(statement(None, ["c"], inputs, [("col", "c")], outputs))
    };
    assert_eq!(
        both(&cases).unwrap_err(),
        FrameError::TwoNumberings("c".into())
    );
}

#[test]
fn what_extends_a_frame_has_its_rows_and_its_fields() {
    let dataset = stored();
    let every = Places::Every(dataset.extent("col"));
    let f = entries(&dataset, every).unwrap();
    let extended = |top: &[&str], name: &str| {
        let af = output(name, [], Some("sum"), term([Expr::field("F", "AF")]));
        let inputs = vec![read_at("F", &f, [("row", "r"), ("col", "c")])];
        let mut statement = statement(Some("F"), ["r", "c"], inputs, [], vec![af]);
        for var in top {
            let role = if *var == "r" { "row" } else { "col" };
            statement.top.push((role.into(), (*var).into()));
        }
        Scheduled::statement(statement)
    };
    let more = extended(&["r"], "x").unwrap();
    let names: Vec<&str> = more
        .fields()
        .iter()
        .map(|field| field.name.as_ref())
        .collect();
    assert_eq!(names, ["AF", "DP", "x"]);
    assert_eq!(more.top()[0].dimension, f.top()[0].dimension);

    assert_eq!(
        extended(&["r"], "AF").unwrap_err(),
        FrameError::RepeatedName("AF".into())
    );
    let not_its_rows = FrameError::NotItsRows("F".into());
    // One row in all, and one for each entry.
    assert_eq!(extended(&[], "x").unwrap_err(), not_its_rows);
    assert_eq!(extended(&["r", "c"], "x").unwrap_err(), not_its_rows);
}

#[test]
fn a_read_takes_places_from_a_small_list_of_them() {
    let dataset = stored();
    let Columns { all, cases, lists } = columns(&dataset);
    let at = |frame: &Scheduled, field: &str| {
        let frame = frame.clone();
        let field = field.into();
        entries(&dataset, Places::At { frame, field })
    };
    let read = at(&lists.materialize(), "up").unwrap();
    assert_eq!(
        read.field("DP").unwrap().nested,
        lists.field("up").unwrap().nested
    );

    let not_a_value = FrameError::NotAValue("col".into());
    assert_eq!(at(&lists, "up").unwrap_err(), not_a_value);
    assert_eq!(at(&lists.materialize(), "w").unwrap_err(), not_a_value);
    assert_eq!(at(&cases.materialize(), "up").unwrap_err(), not_a_value);
    // An index into the cases, and not into the stored columns.
    let own = Body::Index(Subscript::Var("c".into()));
    let own = vec![output("up", [("col", "c")], None, own)];
    let input = |frame| vec![read_at("C", frame, [("col", "c")])];
    let of = |frame| Scheduled::statement(statement(None, ["c"], input(frame), [], own.clone()));
    assert!(at(&of(&all).unwrap().materialize(), "up").is_ok());
    assert!(matches!(
        at(&of(&cases).unwrap().materialize(), "up"),
        Err(FrameError::WrongDimension { .. })
    ));
}

#[test]
fn a_condition_reads_fields_with_one_value_for_each_row() {
    let dataset = stored();
    let f = entries(&dataset, Places::Every(dataset.extent("col"))).unwrap();
    let common = Expr::apply(">", [Expr::field(THIS, "AF"), Expr::field(THIS, "AF")]);
    let kept = f.compact(&common, "up").unwrap();
    assert_eq!(
        kept.field("DP").unwrap().nested,
        f.field("DP").unwrap().nested
    );
    let deep = Expr::apply("is_defined", [Expr::field(THIS, "DP")]);
    assert_eq!(
        f.compact(&deep, "up").unwrap_err(),
        TypeError::UnknownField(FieldRef::new(THIS, "DP")).into()
    );
}

#[test]
fn an_expression_reads_values_and_a_subscript_reads_an_index_field() {
    let dataset = stored();
    let cases = columns(&dataset).cases;
    let with = |body| {
        let mut statement = lists_of(&cases);
        statement.outputs[0].body = body;
        Scheduled::statement(statement).unwrap_err()
    };
    let up = FieldRef::new("C", "up");
    assert_eq!(
        with(term([Expr::Field(up.clone())])),
        FrameError::IndexFieldAsValue(up)
    );
    let w = FieldRef::new("C", "w");
    assert_eq!(
        with(Body::Index(Subscript::Through(w.clone()))),
        FrameError::NotAnIndexField(w)
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn a_generated_scheduled_action_has_a_meaning(
        (dataset, action) in generated(700, |c| {
            let dataset = dataset(c);
            let action = scheduled_action(c, &dataset);
            (dataset, action)
        })
    ) {
        let meaning = action.meaning().unwrap();
        let read = |source: &_, frame: &_| dataset.read(source, frame);
        prop_assert!(eval(&meaning, &read, OnError::Raise).is_ok());
    }
}

#[test]
fn a_scheduled_action_prints_with_both_brackets() {
    let dataset = stored();
    let (rows, cols) = tracer([&dataset.rows, &dataset.cols, &dataset.entries], 0.01, 0.95);
    let expected = "\
F0[col] = read C.{s, pop}[col]
F1 = compact(F0, (pop == \"EUR\"))    # with up_c
F2.s[][c1] = F1.s[c1]    # materialize
F2.up_c[][c1] = F1.up_c[c1]
F3[row] = read R.{rid, AF}[row], E.{GT, DP}[row][F2.up_c[][col]]
F4 = compact(F3, (AF > 0.01))    # with up_r
F5 = F4 + n[r1] += count() over c1
        + called[r1] += count() over c1  weight is_defined(F4.GT[r1][c1])
F6 = F5 + cr[r1] = (if (F5.n[r1] == 0) then NA else (F5.called[r1] / F5.n[r1]))
F7 = compact(F6, (cr > 0.95))    # with up_r1
F8.dp[][c1] += mean(F7.DP[r2][c1]) over r2
F9.s[c1] = F2.s[][c1]
F9.dp[c1] = F8.dp[][c1]
collect F9
";
    assert_eq!(cols.to_string(), expected);
    let ScheduledAction::Collect(rows) = rows;
    assert_eq!(rows.to_string(), "rid[row], cr[row]");
}
