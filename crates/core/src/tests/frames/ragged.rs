//! The typing rules of ragged dimensions, each where it holds and where it does not.

use std::collections::BTreeMap;

use super::{rejected, stored};
use crate::expr::Expr;
use crate::frames::{
    Action, Body, Clause, Dimension, DimensionKind, Domain, FieldType, Frame, FrameError, Input,
    Key, ReadPart, Scheduled, SourceId, Statement, Subscript,
};
use crate::restrict::restrict;
use crate::schedule::{Limits, schedule};
use crate::testing::Choices;
use crate::testing::frames::{
    Dataset, at, dimension, input, statement, term, through, var, weighted,
};
use crate::types::{HailType, Name, Value};

/// The rows, the alleles of each, and a filter of the rows.
fn frames() -> (Dataset, Frame, Frame, Frame) {
    let dataset = stored().with_ragged(&mut Choices::new(vec![1; 40]));
    let alleles = dataset
        .stored()
        .into_iter()
        .find(|frame| frame.roles().contains_key("allele") && frame.roles().len() == 2);
    let rows = dataset.rows.clone();
    let keep = Expr::apply("is_defined", [Expr::field("this", "gene")]);
    let kept = rows.filter(&keep, "up").unwrap();
    (dataset, rows, alleles.unwrap(), kept)
}

fn index(statement: Statement<Expr>) -> Frame {
    Frame::index(statement).unwrap()
}

/// `AC` at each allele of some rows, for a row that an input has.
fn gathered(
    vars: [(&str, Dimension); 2],
    mut inputs: Vec<Input>,
    alleles: &Frame,
    row: Subscript,
) -> Statement<Expr> {
    inputs.push(input("A", alleles, [("row", row), ("allele", var("a"))]));
    let to = at([("row", var(vars[0].0)), ("allele", var("a"))]);
    statement(
        vars,
        inputs,
        to,
        [("AC", None, term([Expr::field("A", "AC")]))],
    )
}

#[test]
fn a_header_goes_through_an_index_field() {
    let (_, rows, alleles, kept) = frames();
    let vars = [
        ("r1", dimension(&kept, "row")),
        ("a", dimension(&alleles, "allele")),
    ];
    let frame = index(gathered(
        vars.clone(),
        vec![input("R1", &kept, [("row", var("r1"))])],
        &alleles,
        through("R1", "up"),
    ));
    assert_eq!(frame.roles()["allele"], alleles.roles()["allele"]);
    assert_ne!(frame.header(), alleles.header());

    // A copy of the index field is the same path.
    let copy = index(statement(
        [("r1", dimension(&kept, "row"))],
        vec![input("R1", &kept, [("row", var("r1"))])],
        at([("row", var("r1"))]),
        [("copied", None, Body::Index(through("R1", "up")))],
    ));
    let same = index(gathered(
        vars.clone(),
        vec![input("F", &copy, [("row", var("r1"))])],
        &alleles,
        through("F", "copied"),
    ));
    assert_eq!(frame.header(), same.header());

    // One that only finds the same row is not.
    let found = kept.lookup(&["rid".into()], &rows, "at").unwrap();
    let vars = [
        ("r1", dimension(&kept, "row")),
        ("a", dimension(&alleles, "allele")),
    ];
    let mut two = gathered(
        vars,
        vec![input("L", &found, [("row", var("r1"))])],
        &alleles,
        through("L", "at"),
    );
    two.outputs[0].lines[0].over.inputs.push(input(
        "B",
        &alleles,
        [("row", through("L", "up")), ("allele", var("a"))],
    ));
    let FrameError::WrongParent {
        subscript,
        role,
        expected,
        found,
        ..
    } = rejected(two)
    else {
        panic!("another error")
    };
    let words = [&*subscript, &*role, &*expected, &*found];
    assert_eq!(words, ["a", "allele", "up[r1]", "at[r1]"]);
}

#[test]
fn a_coordinate_is_read_under_its_own_parent() {
    let (_, _, alleles, _) = frames();
    let (row, allele) = (dimension(&alleles, "row"), dimension(&alleles, "allele"));
    let product = |second: &str| {
        statement(
            [
                ("r", row.clone()),
                ("r2", row.clone()),
                ("a", allele.clone()),
            ],
            vec![
                input("A", &alleles, [("row", var("r")), ("allele", var("a"))]),
                input("B", &alleles, [("row", var(second)), ("allele", var("a"))]),
                input("C", &alleles, [("row", var("r2")), ("allele", var("a2"))]),
            ],
            at([("row", var("r"))]),
            [("n", Some("sum"), term([Expr::field("B", "AC")]))],
        )
    };
    let mut same = product("r");
    same.outputs[0].lines[0]
        .over
        .vars
        .push(("a2".into(), allele.clone()));
    let clause = (Name::from("a2"), Clause::Reduce);
    same.outputs[0].lines[0].over.clauses.push(clause.clone());
    assert!(Frame::index(same).is_ok());
    let mut other = product("r2");
    other.outputs[0].lines[0]
        .over
        .vars
        .push(("a2".into(), allele.clone()));
    other.outputs[0].lines[0].over.clauses.push(clause);
    assert!(matches!(rejected(other), FrameError::WrongParent { .. }));
}

#[test]
fn a_child_does_not_outlive_its_parent() {
    let (_, _, alleles, kept) = frames();
    let read = || {
        vec![input(
            "A",
            &alleles,
            [("row", var("r")), ("allele", var("a"))],
        )]
    };
    let vars = || {
        [
            ("r", dimension(&alleles, "row")),
            ("a", dimension(&alleles, "allele")),
        ]
    };
    let sum = || [("n", Some("sum"), term([Expr::field("A", "AC")]))];
    let error = rejected(statement(vars(), read(), at([("allele", var("a"))]), sum()));
    let expected = FrameError::ParentNotKept {
        kept: "allele".into(),
        parent: "row".into(),
    };
    assert_eq!(error, expected);
    assert!(Frame::index(statement(vars(), read(), at([("row", var("r"))]), sum())).is_ok());

    // An index field has to say which parent it lands under, too.
    let own = |to| {
        let (r1, a) = (dimension(&kept, "row"), dimension(&alleles, "allele"));
        statement(
            [("r1", r1), ("a", a)],
            vec![
                input("R1", &kept, [("row", var("r1"))]),
                input(
                    "A",
                    &alleles,
                    [("row", through("R1", "up")), ("allele", var("a"))],
                ),
            ],
            to,
            [("own", None, Body::Index(var("a")))],
        )
    };
    let frame = index(own(at([("row1", var("r1")), ("allele", var("a"))])));
    assert_eq!(
        frame.lands_under(&"own".into()),
        frame.header().under["allele"]
    );
    // The row it is in is written, and the filtered one is told by it.
    let frame = index(own(at([
        ("row", through("R1", "up")),
        ("allele", var("a")),
    ])));
    assert_eq!(frame.header(), alleles.header());
}

#[test]
fn a_variable_comes_after_what_it_is_under() {
    let (_, _, alleles, _) = frames();
    let read = vec![input(
        "A",
        &alleles,
        [("row", var("r")), ("allele", var("a"))],
    )];
    let vars = [
        ("a", dimension(&alleles, "allele")),
        ("r", dimension(&alleles, "row")),
    ];
    let to = at([]);
    let error = rejected(statement(vars, read, to, [("n", Some("count"), term([]))]));
    let expected = FrameError::BeforeItsParent {
        var: "a".into(),
        parent: "r".into(),
    };
    assert_eq!(error, expected);
}

#[test]
fn a_stored_frame_has_the_parents_of_what_it_is_over() {
    let (_, rows, alleles, _) = frames();
    let source = SourceId {
        path: "mt".into(),
        version: "1".into(),
    };
    let (row, allele) = (dimension(&rows, "row"), dimension(&alleles, "allele"));
    let read = |roles: &[(&str, &Dimension)]| {
        let roles = roles
            .iter()
            .map(|(role, over)| (Name::from(*role), (*over).clone()));
        Frame::read(&source, "X", roles.collect(), vec![])
    };
    let expected = FrameError::NoParent {
        role: "allele".into(),
        parent: "row".into(),
    };
    assert_eq!(read(&[("allele", &allele)]).unwrap_err(), expected);
    assert!(read(&[("allele", &allele), ("other", &row)]).is_ok());
    // Two could be it, and neither has its name.
    let two = [("allele", &allele), ("other", &row), ("third", &row)];
    assert_eq!(read(&two).unwrap_err(), expected);
    assert!(read(&[("allele", &allele), ("other", &row), ("row", &row)]).is_ok());

    // A parent that is ragged itself is under the same row.
    let kind = DimensionKind::Discrete {
        key: Key::Range,
        ties: false,
    };
    let parents = [
        ("row".into(), row.clone()),
        ("allele".into(), allele.clone()),
    ];
    let inner = Dimension::read_under(&source, "inner", kind.clone(), parents.into()).unwrap();
    assert!(read(&[("allele", &allele), ("inner", &inner), ("row", &row)]).is_ok());
    let alone = Dimension::read_under(&source, "inner", kind, [("allele".into(), allele)].into());
    assert_eq!(alone.unwrap_err(), expected);
}

#[test]
fn the_elements_of_an_array_are_under_every_role() {
    let (dataset, ..) = frames();
    let list = Expr::Literal(
        HailType::array(HailType::Str),
        Value::Array(vec![Value::NA]),
    );
    let entries = &dataset.entries;
    let lists = index(statement(
        [
            ("r", dimension(entries, "row")),
            ("c", dimension(entries, "col")),
        ],
        vec![input("E", entries, [("row", var("r")), ("col", var("c"))])],
        at([("row", var("r")), ("col", var("c"))]),
        [
            ("list", None, term([list])),
            ("own", None, Body::Index(var("c"))),
            ("DP", None, term([Expr::field("E", "DP")])),
        ],
    ));
    let elements = lists.elements("list", "elem").unwrap();
    let elem = dimension(&elements, "elem");
    let parents: BTreeMap<_, _> = lists.roles().clone();
    assert_eq!(*elem.parents(), parents);
    let types: Vec<_> = elements
        .fields()
        .map(|(name, ty)| (&**name, ty.clone()))
        .collect();
    let value = |ty| FieldType::Value(ty);
    assert_eq!(
        types,
        [
            ("elem", value(HailType::Str)),
            ("pos", value(HailType::Int32))
        ]
    );
    // Each call makes a new dimension.
    assert_ne!(
        dimension(&lists.elements("list", "elem").unwrap(), "elem"),
        elem
    );

    let error = |field, label| lists.elements(field, label).unwrap_err();
    assert_eq!(error("DP", "elem"), FrameError::NotAnArray("DP".into()));
    assert!(matches!(
        error("own", "elem"),
        FrameError::IndexFieldAsValue(_)
    ));
    assert!(matches!(error("none", "elem"), FrameError::Type(_)));
    assert_eq!(error("list", "row"), FrameError::RepeatedName("row".into()));
}

/// Each is an error that names what is not built.
#[test]
fn what_is_not_built_for_ragged_dimensions_is_an_error() {
    let (dataset, _, alleles, _) = frames();
    let keep = Expr::apply("is_defined", [Expr::field("this", "AC")]);
    let under = FrameError::UnderAParent("allele".into());
    assert_eq!(alleles.filter(&keep, "up").unwrap_err(), under);
    assert_eq!(alleles.sort(&["AC".into()], "up").unwrap_err(), under);
    assert_eq!(alleles.group(&["AC".into()], "to").unwrap_err(), under);

    let action = Action::Collect(alleles.clone());
    let expected =
        "[allele, row] {AC, name}: running a program that has a ragged dimension is not built yet";
    assert_eq!(restrict(&action).unwrap_err().to_string(), expected);
    let error = schedule(&action, &dataset, Limits::default()).unwrap_err();
    assert_eq!(error.to_string(), expected);
    let part = ReadPart {
        frame: alleles,
        fields: vec!["AC".into()],
        nested: vec![],
    };
    let error = Scheduled::read(&["row", "allele"], vec![part]).unwrap_err();
    assert_eq!(error.to_string(), expected);
}

/// `up` is one-to-one, and what it is read at is not.
#[test]
fn two_rows_that_go_to_one_place_collide() {
    let (_, rows, _, _) = frames();
    let (groups, members) = rows.group(&["gene".into()], "to").unwrap();
    let keep = Expr::apply("is_defined", [Expr::field("this", "gene")]);
    let kept = groups.filter(&keep, "up").unwrap();
    let asking = members.lookup(&["gene".into()], &groups, "at").unwrap();
    let back = index(statement(
        [("g", dimension(&kept, "row"))],
        vec![input("K", &kept, [("row", var("g"))])],
        at([("row", through("K", "up"))]),
        [("down", None, Body::Index(var("g")))],
    ));
    let to_kept = index(statement(
        [("r", dimension(&rows, "row"))],
        vec![
            input("M", &asking, [("row", var("r"))]),
            input("B", &back, [("row", through("M", "at"))]),
        ],
        at([("row", var("r"))]),
        [("kept", None, Body::Index(through("B", "down")))],
    ));
    let written = statement(
        [("r", dimension(&rows, "row"))],
        vec![
            input("R", &rows, [("row", var("r"))]),
            input("T", &to_kept, [("row", var("r"))]),
            input("K", &kept, [("row", through("T", "kept"))]),
        ],
        at([("row", through("K", "up"))]),
        [("AF", None, term([Expr::field("R", "AF")]))],
    );
    assert_eq!(rejected(written), FrameError::NeedsAggregator("AF".into()));
}

/// The calls of each entry, `GT` that holds the alleles and `num` that does not say what it counts.
fn calls(dataset: &Dataset) -> Frame {
    let mut stored = dataset.stored().into_iter();
    let calls = stored.find(|frame| frame.field("GT").is_some() && frame.field("num").is_some());
    calls.unwrap()
}

/// Some values at each entry, for a row that an input has.
fn at_each(
    calls: &Frame,
    rows: &Frame,
    row: Subscript,
    outputs: [(&str, Option<&str>, Body<Expr>); 1],
) -> Statement<Expr> {
    statement(
        [
            ("r1", dimension(rows, "row")),
            ("c", dimension(calls, "col")),
        ],
        vec![
            input("R1", rows, [("row", var("r1"))]),
            input("G", calls, [("row", row), ("col", var("c"))]),
        ],
        at([("row", var("r1")), ("col", var("c"))]),
        outputs,
    )
}

#[test]
fn a_call_that_moves_holds_the_same_alleles() {
    let (dataset, _, alleles, kept) = frames();
    let calls = calls(&dataset);
    let gt = || [("GT", None, term([Expr::field("G", "GT")]))];
    let moved = index(at_each(&calls, &kept, through("R1", "up"), gt()));
    let copies = moved.elements("GT", "copy").unwrap();
    let Some(FieldType::Index(to)) = copies.field("elem") else {
        panic!("it points to an allele")
    };
    assert_eq!(to.into, dimension(&alleles, "allele"));
    assert!(to.never_na && !to.one_to_one && !to.onto && !to.keeps_order);
    assert_eq!(copies.fields().count(), 1);

    // It is read where the call came from, and nowhere else.
    let read = |row| {
        statement(
            [
                ("r1", dimension(&copies, "row")),
                ("c", dimension(&copies, "col")),
                ("i", dimension(&copies, "copy")),
            ],
            vec![
                input("R1", &kept, [("row", var("r1"))]),
                input(
                    "C",
                    &copies,
                    [("row", var("r1")), ("col", var("c")), ("copy", var("i"))],
                ),
                input(
                    "A",
                    &alleles,
                    [("row", row), ("allele", through("C", "elem"))],
                ),
            ],
            at([("col", var("c"))]),
            [("n", Some("sum"), term([Expr::field("A", "AC")]))],
        )
    };
    assert!(Frame::index(read(through("R1", "up"))).is_ok());
    let found = kept.lookup(&["rid".into()], &dataset.rows, "at").unwrap();
    let mut other = read(through("L", "at"));
    let lookup = input("L", &found, [("row", var("r1"))]);
    other.outputs[0].lines[0].over.inputs.push(lookup);
    assert!(matches!(rejected(other), FrameError::WrongParent { .. }));
}

/// A filter carries it, and then the row is the one that was filtered.
#[test]
fn a_filter_carries_what_a_call_holds() {
    let (dataset, rows, alleles, _) = frames();
    let calls = calls(&dataset);
    let first = index(statement(
        [
            ("r", dimension(&rows, "row")),
            ("c", dimension(&calls, "col")),
        ],
        vec![input("G", &calls, [("row", var("r")), ("col", var("c"))])],
        at([("row", var("r"))]),
        [
            ("GT", Some("first"), term([Expr::field("G", "GT")])),
            ("n", Some("count"), term([])),
        ],
    ));
    let is_het = Expr::apply("is_het", [Expr::field("this", "GT")]);
    let kept = first.filter(&is_het, "up").unwrap();
    let held = kept.held(&"GT".into()).unwrap();
    assert_eq!(held.into, dimension(&alleles, "allele"));
    assert_eq!(held.under["row"].to_string(), "up[row]");
    let copies = kept.elements("GT", "copy").unwrap();
    let read = statement(
        [
            ("r1", dimension(&kept, "row")),
            ("i", dimension(&copies, "copy")),
        ],
        vec![
            input("K", &kept, [("row", var("r1"))]),
            input("C", &copies, [("row", var("r1")), ("copy", var("i"))]),
            input(
                "A",
                &alleles,
                [
                    ("row", through("K", "up")),
                    ("allele", through("C", "elem")),
                ],
            ),
        ],
        at([]),
        [("n", Some("sum"), term([Expr::field("A", "AC")]))],
    );
    assert!(Frame::index(read).is_ok());
}

#[test]
fn a_call_does_not_outlive_the_row_of_its_alleles() {
    let (dataset, rows, ..) = frames();
    let calls = calls(&dataset);
    let mut by_column = at_each(
        &calls,
        &rows,
        var("r1"),
        [("GT", Some("first"), term([Expr::field("G", "GT")]))],
    );
    by_column.outputs[0].lines[0].over.to.remove("row");
    by_column.outputs[0].lines[0].over.clauses = vec![("r1".into(), Clause::Reduce)];
    let expected = FrameError::ParentNotKept {
        kept: "GT".into(),
        parent: "row".into(),
    };
    assert_eq!(rejected(by_column.clone()), expected);
    // One that holds nothing can.
    by_column.outputs[0].lines[0].value = term([Expr::field("G", "num")]);
    let plain = Frame::index(by_column).unwrap();
    assert!(plain.held(&"GT".into()).is_none());
}

#[test]
fn calls_that_are_used_together_hold_the_same() {
    let (dataset, rows, ..) = frames();
    let calls = calls(&dataset);
    let made = |value: Expr| {
        let at = at_each(&calls, &rows, var("r1"), [("x", None, term([value]))]);
        Frame::index(at).map(|frame| frame.held(&"x".into()).is_some())
    };
    let [gt, num] = ["GT", "num"].map(|field| Expr::field("G", field));
    let hom_ref = Expr::Literal(HailType::Call, Value::Call(4));
    let differ = FrameError::CallsDiffer("allele of r1".into(), "no dimension".into());
    let equal = |a: &Expr, b: &Expr| made(Expr::apply("==", [a.clone(), b.clone()]));
    assert_eq!(equal(&gt, &gt), Ok(false));
    assert_eq!(equal(&gt, &hom_ref), Ok(false));
    assert_eq!(equal(&gt, &num), Err(differ.clone()));
    let either = |a: &Expr, b: &Expr| {
        let is_known = Expr::apply("is_defined", [a.clone()]);
        made(Expr::if_else(is_known, a.clone(), b.clone()))
    };
    assert_eq!(either(&gt, &hom_ref), Ok(true));
    assert_eq!(either(&hom_ref, &gt), Ok(true));
    assert_eq!(either(&hom_ref, &hom_ref), Ok(false));
    assert_eq!(either(&gt, &num), Err(differ.clone()));
    assert_eq!(
        made(Expr::apply("coalesce", [gt.clone(), num])),
        Err(differ)
    );
    assert_eq!(made(Expr::apply("n_alt_alleles", [gt.clone()])), Ok(false));

    let list = HailType::array(HailType::Int32);
    let list = Expr::Literal(list, Value::Array(vec![Value::Int32(0)]));
    let renumbered = made(Expr::apply("lgt_to_gt", [gt.clone(), list]));
    assert!(matches!(renumbered, Err(FrameError::CallsDiffer(..))));
    let inside = Expr::Struct(vec![("a".into(), gt)]);
    assert_eq!(made(inside), Err(FrameError::HeldInStruct));
}

#[test]
fn a_call_is_looked_up_in_what_its_numbers_count() {
    let (dataset, rows, alleles, kept) = frames();
    let calls = calls(&dataset);
    let num = Name::from("num");
    let same = calls.lookup_number(&num, &alleles, "to").unwrap();
    assert_eq!(same.held(&"to".into()), calls.held(&"GT".into()));
    assert!(same.held(&num).is_none());
    // Something else that is over the same dimensions does as well.
    let source = SourceId {
        path: "mt".into(),
        version: "1".into(),
    };
    let mut roles = calls.roles().clone();
    roles.insert("allele".into(), dimension(&alleles, "allele"));
    let depths = Frame::read(&source, "D", roles, vec![]).unwrap();
    let found = calls.lookup_number(&num, &depths, "to").unwrap();
    assert_eq!(found.held(&"to".into()), calls.held(&"GT".into()));
    // The calls are over the columns, and the numbers count those here.
    let first = index(statement(
        [
            ("r", dimension(&rows, "row")),
            ("c", dimension(&calls, "col")),
        ],
        vec![input("G", &calls, [("row", var("r")), ("col", var("c"))])],
        at([("row", var("r"))]),
        [("num", Some("first"), term([Expr::field("G", "num")]))],
    ));
    let columns = first.lookup_number(&num, &dataset.cols, "to").unwrap();
    let held = columns.held(&"to".into()).unwrap();
    assert_eq!(held.into, dimension(&calls, "col"));
    assert!(held.under.is_empty());

    let error = |calls: &Frame, into: &Frame| calls.lookup_number(&num, into, "to").unwrap_err();
    let not_one = |into: &Frame| FrameError::NotOneToCount(into.to_string());
    // Nothing is new, two are, and one is under another row.
    assert_eq!(error(&calls, &rows), not_one(&rows));
    assert_eq!(error(&first, &depths), not_one(&depths));
    let gathered = index(gathered(
        [
            ("r1", dimension(&kept, "row")),
            ("a", dimension(&alleles, "allele")),
        ],
        vec![input("R1", &kept, [("row", var("r1"))])],
        &alleles,
        through("R1", "up"),
    ));
    assert_eq!(error(&calls, &gathered), not_one(&gathered));
    let gt = [("num", None, term([Expr::field("G", "num")]))];
    let moved = index(at_each(&calls, &kept, through("R1", "up"), gt));
    let held = moved.lookup_number(&num, &gathered, "to").unwrap();
    let held = held.held(&"to".into()).unwrap();
    assert_eq!(held.under, gathered.header().under["allele"]);
    assert_eq!(error(&moved, &alleles), not_one(&alleles));

    let entries = &dataset.entries;
    let field = entries.lookup_number(&"DP".into(), &alleles, "to");
    assert_eq!(field.unwrap_err(), FrameError::NotACall("DP".into()));
    let plain = calls.elements("num", "copy").unwrap_err();
    assert_eq!(plain, FrameError::CountsNothing(num));
}

/// Even if nothing of it is ragged, a program with such a call does not run yet.
#[test]
fn what_is_not_built_for_calls_is_an_error() {
    let (dataset, rows, ..) = frames();
    let calls = calls(&dataset);
    let first = index(statement(
        [
            ("r", dimension(&rows, "row")),
            ("c", dimension(&calls, "col")),
        ],
        vec![input("G", &calls, [("row", var("r")), ("col", var("c"))])],
        at([("row", var("r"))]),
        [("num", Some("first"), term([Expr::field("G", "num")]))],
    ));
    let columns = first.lookup_number(&"num".into(), &dataset.cols, "to");
    let action = Action::Collect(columns.unwrap());
    let error = restrict(&action).unwrap_err();
    assert!(matches!(error, FrameError::RaggedNotRun(_)));
    assert!(schedule(&action, &dataset, Limits::default()).is_err());
    let part = ReadPart {
        frame: calls,
        fields: vec!["GT".into()],
        nested: vec![],
    };
    let error = Scheduled::read(&["row", "col"], vec![part]).unwrap_err();
    assert!(matches!(error, FrameError::RaggedNotRun(_)));
}

/// A frame that lists what calls count has every other role where they have it.
#[test]
fn what_calls_count_is_listed_in_the_same_place() {
    let (dataset, rows, alleles, _) = frames();
    let source = SourceId {
        path: "mt".into(),
        version: "1".into(),
    };
    let (row, col) = (dimension(&rows, "row"), dimension(&dataset.cols, "col"));
    let allele = dimension(&alleles, "allele");
    let read = |roles: &[(&str, &Dimension)]| {
        let roles = roles
            .iter()
            .map(|(role, over)| (Name::from(*role), (*over).clone()));
        Frame::read(&source, "X", roles.collect(), vec![]).unwrap()
    };
    let hom_ref = || Expr::Literal(HailType::Call, Value::Call(4));
    let num = Name::from("num");

    // The alleles of the second row, where the other frame has those of the first.
    let under = |parent: &str| {
        index(statement(
            [
                ("r", row.clone()),
                ("r2", row.clone()),
                ("a", allele.clone()),
            ],
            vec![
                input("R", &rows, [("row", var("r"))]),
                input("R2", &rows, [("row", var("r2"))]),
                input("A", &alleles, [("row", var(parent)), ("allele", var("a"))]),
            ],
            at([("row", var("r")), ("row2", var("r2")), ("allele", var("a"))]),
            [("num", None, term([hom_ref()]))],
        ))
    };
    let columns = read(&[
        ("row", &row),
        ("row2", &row),
        ("allele", &allele),
        ("col", &col),
    ]);
    let not_one = |into: &Frame| Err(FrameError::NotOneToCount(into.to_string()));
    let looked_up = |calls: &Frame, into: &Frame| calls.lookup_number(&num, into, "to").map(|_| ());
    assert_eq!(looked_up(&under("r"), &columns), Ok(()));
    assert_eq!(looked_up(&under("r2"), &columns), not_one(&columns));

    // Two rows of it would be the one here.
    let calls = calls(&dataset);
    let twice = read(&[("row", &row), ("other", &row), ("allele", &allele)]);
    assert_eq!(looked_up(&calls, &twice), not_one(&twice));

    // Another role is under what they count, and here it is under an allele that a call has.
    let kind = DimensionKind::Discrete {
        key: Key::Range,
        ties: false,
    };
    let parents = [
        ("row".into(), row.clone()),
        ("allele".into(), allele.clone()),
    ];
    let inner = Dimension::read_under(&source, "inner", kind, parents.into()).unwrap();
    let inside = read(&[("row", &row), ("allele", &allele), ("inner", &inner)]);
    let copies = calls.elements("GT", "copy").unwrap();
    let of_copies = index(statement(
        [
            ("r", row.clone()),
            ("c", col.clone()),
            ("i", dimension(&copies, "copy")),
            ("k", inner),
        ],
        vec![
            input(
                "C",
                &copies,
                [("row", var("r")), ("col", var("c")), ("copy", var("i"))],
            ),
            input(
                "X",
                &inside,
                [
                    ("row", var("r")),
                    ("allele", through("C", "elem")),
                    ("inner", var("k")),
                ],
            ),
        ],
        at([
            ("row", var("r")),
            ("col", var("c")),
            ("copy", var("i")),
            ("inner", var("k")),
        ]),
        [("num", None, term([hom_ref()]))],
    ));
    assert_eq!(looked_up(&of_copies, &inside), not_one(&inside));

    // The points of a genome are not listed.
    let domain = Domain {
        contig: "chr1".into(),
        length: 9,
    };
    let genome = Dimension::continuous("genome", domain);
    let points = Frame::points(&genome).unwrap();
    let at_each_point = FrameError::AtEachPoint("genome".into());
    assert_eq!(looked_up(&calls, &points), Err(at_each_point));

    let read_calls = |ty: HailType, lists: &Frame| {
        let holds = vec![("GT".into(), lists.clone())];
        let fields = vec![("GT".into(), ty)];
        let roles = calls.roles().clone();
        Frame::read_calls(&source, "G", roles, fields, holds).map(|_| ())
    };
    assert_eq!(read_calls(HailType::Call, &alleles), Ok(()));
    let no_call = FrameError::NotACall("GT".into());
    assert_eq!(read_calls(HailType::Int32, &alleles), Err(no_call));
    let copied = index(statement(
        [("r", row), ("a", allele)],
        vec![input(
            "A",
            &alleles,
            [("row", var("r")), ("allele", var("a"))],
        )],
        at([("row", var("r")), ("allele", var("a"))]),
        [("AC", None, term([Expr::field("A", "AC")]))],
    ));
    let stored = read_calls(HailType::Call, &copied);
    assert_eq!(stored, Err(FrameError::NotStored));
}

/// Wherever an expression is, and in every line.
#[test]
fn every_expression_is_checked_for_what_its_calls_hold() {
    let (dataset, rows, alleles, _) = frames();
    let calls = calls(&dataset);
    let same = |input: &str| {
        let fields = ["GT", "num"].map(|field| Expr::field(input, field));
        Expr::apply("==", fields)
    };
    let counted = [("n", Some("count"), weighted([], same("G")))];
    let error = rejected(at_each(&calls, &rows, var("r1"), counted));
    assert!(matches!(error, FrameError::CallsDiffer(..)));

    let first = |field| [("GT", Some("first"), term([Expr::field("G", field)]))];
    let mut two = at_each(&calls, &rows, var("r1"), first("GT"));
    let other = at_each(&calls, &rows, var("r1"), first("num"));
    let [output] = &mut two.outputs[..] else {
        panic!("it has one field")
    };
    output.lines.extend(other.outputs[0].lines.clone());
    assert!(matches!(rejected(two), FrameError::CallsDiffer(..)));
    let mut two = at_each(&calls, &rows, var("r1"), first("GT"));
    let line = two.outputs[0].lines[0].clone();
    two.outputs[0].lines.push(line);
    let held = index(two).held(&"GT".into());
    assert_eq!(held.unwrap().into, dimension(&alleles, "allele"));

    let by_row = index(statement(
        [
            ("r", dimension(&rows, "row")),
            ("c", dimension(&calls, "col")),
        ],
        vec![input("G", &calls, [("row", var("r")), ("col", var("c"))])],
        at([("row", var("r"))]),
        ["GT", "num"].map(|field| (field, Some("first"), term([Expr::field("G", field)]))),
    ));
    let error = by_row.filter(&same("this"), "up").unwrap_err();
    assert!(matches!(error, FrameError::CallsDiffer(..)));
}
