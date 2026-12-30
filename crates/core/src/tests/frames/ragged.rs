//! The typing rules of ragged dimensions, each where it holds and where it does not.

use std::collections::BTreeMap;

use super::{rejected, stored};
use crate::expr::Expr;
use crate::frames::{
    Action, Body, Clause, Dimension, DimensionKind, FieldType, Frame, FrameError, Input, Key,
    ReadPart, Scheduled, SourceId, Statement, Subscript,
};
use crate::restrict::restrict;
use crate::schedule::{Limits, schedule};
use crate::testing::Choices;
use crate::testing::frames::{Dataset, at, dimension, input, statement, term, through, var};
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
    two.branches[0].inputs.push(input(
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
    same.branches[0].vars.push(("a2".into(), allele.clone()));
    let clause = (Name::from("a2"), Clause::Reduce);
    same.branches[0].clauses.push(clause.clone());
    assert!(Frame::index(same).is_ok());
    let mut other = product("r2");
    other.branches[0].vars.push(("a2".into(), allele.clone()));
    other.branches[0].clauses.push(clause);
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
