//! What a scheduled frame may be made of.

use proptest::prelude::*;

use crate::expr::{Expr, FieldRef, TypeError};
use crate::frames::{
    Body, Cuts, FieldType, Frame, FrameError, Lookup, Places, ReadPart, ReadStrips, Scheduled,
    ScheduledAction, ScheduledBody, ScheduledInput, ScheduledKind, ScheduledStatement,
    ScheduledSubscript, Subscript, THIS, Target, Term, Tiles,
};
use crate::layout::{Coord, Level, Stored};
use crate::model::{OnError, eval};
use crate::schedule::Metadata;
use crate::testing::frames::{Dataset, dataset, term, with_sites};
use crate::testing::scheduled::{
    dimension, found_by, output, read_at, scheduled_action, sites, statement,
};
use crate::testing::{Choices, generated};
use crate::types::{Name, Value};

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
            statement
                .top
                .push((role.into(), Target::Var((*var).into())));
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
        let of = dataset.extent("col");
        entries(&dataset, Places::At { frame, field, of })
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

/// Entries that are held at the cases, gathered at those of them with a weight.
#[test]
fn a_gather_is_by_the_numbers_that_the_lists_have() {
    let dataset = stored();
    let Columns { cases, lists, .. } = columns(&dataset);
    let lists = lists.materialize();
    let places = Places::At {
        frame: lists.clone(),
        field: "up".into(),
        of: dataset.extent("col"),
    };
    let f = entries(&dataset, places).unwrap();
    let gathered = |cases: &Scheduled, role: &str| {
        let weighed = Expr::apply("is_defined", [Expr::field(THIS, "w")]);
        let fewer = cases.compact(&weighed, "up2").unwrap();
        let up = Body::Index(Subscript::Through(FieldRef::new("C", "up2")));
        let up = vec![output("up2", [("kept", "d")], None, up)];
        let inputs = vec![read_at("C", &fewer, [("col", "d")])];
        let k = Scheduled::statement(statement(None, ["d"], inputs, [], up)).unwrap();
        let mut rows = read_at("F", &f, [("row", "r")]);
        let through = Subscript::Through(FieldRef::new("K", "up2"));
        rows.at.insert("col".into(), through.into());
        let inputs = vec![rows, read_at("K", &k, [("kept", "d")])];
        let dp = output("x", [(role, "d")], None, term([Expr::field("F", "DP")]));
        let row = [("row", "r")];
        Scheduled::statement(statement(Some("F"), ["r", "d"], inputs, row, vec![dp]))
    };
    // The lists count the cases from 0. A filter of them keeps the numbers of the stored columns.
    let at = [("col", "c")];
    let w = output("w", [], None, term([Expr::field("K", "w")]));
    let opened = statement(None, ["c"], vec![read_at("K", &lists, at)], at, vec![w]);
    let opened = Scheduled::statement(opened).unwrap();
    let x = gathered(&opened, "kept").unwrap();
    assert_eq!(*x.field("x").unwrap().nested[0].0, *"kept");
    assert_eq!(
        gathered(&cases, "kept").unwrap_err(),
        FrameError::TwoNumberings("up2".into())
    );
    // F has its own lists over the role `col`.
    assert_eq!(
        gathered(&opened, "col").unwrap_err(),
        FrameError::TwoDimensions("col".into())
    );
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
    let with = |body: Body<Expr>| {
        let mut statement = lists_of(&cases);
        statement.outputs[0].body = body.into();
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

#[test]
fn a_lookup_is_in_the_lists_of_a_whole_key() {
    let dataset = stored();
    let part = |frame: &Frame, fields: &[&str]| ReadPart {
        frame: frame.clone(),
        fields: fields.iter().map(|name| (*name).into()).collect(),
        nested: vec![],
    };
    let parts = vec![part(&dataset.rows, &["rid", "gene"])];
    let rows = Scheduled::read(&["row"], parts).unwrap();
    let parts = vec![part(&dataset.table, &["name", "score"])];
    let table = Scheduled::read(&["row"], parts).unwrap();
    // Under other names. The key is still known.
    let copy = |to, from| {
        let value = term([Expr::field("T", from)]);
        output(to, [("t", "t")], None, value)
    };
    let of_table = vec![read_at("T", &table, [("row", "t")])];
    let lists = vec![copy("key", "name"), copy("name", "score")];
    let lists = Scheduled::statement(statement(None, ["t"], of_table, [], lists)).unwrap();

    let looked_up = |asked: &str, key: &[&str], into: ScheduledInput| {
        let lookup = Lookup {
            at: key.iter().map(|_| FieldRef::new("R", asked)).collect(),
            key: key.iter().map(|name| FieldRef::new("T", name)).collect(),
        };
        let found = output("at", [], None, ScheduledBody::Lookup(lookup));
        let row = [("row", "r")];
        let inputs = vec![read_at("R", &rows, row), into];
        Scheduled::statement(statement(Some("R"), ["r"], inputs, row, vec![found]))
    };
    let whole = || read_at("T", &lists, []);
    let found = looked_up("gene", &["key"], whole()).unwrap();
    let at = found.field("at").unwrap();
    assert!(matches!(&at.ty, FieldType::Index(ty) if ty.into == dimension(&lists, "t")));

    let rejected = |asked, key: &[&str], into| looked_up(asked, key, into).unwrap_err();
    let not_the_key = rejected("gene", &["name"], whole());
    assert!(matches!(not_the_key, FrameError::NoKey(_)), "{not_the_key}");
    let wrong_type = rejected("rid", &["key"], whole());
    assert!(matches!(wrong_type, FrameError::WrongKey { .. }));
    assert!(looked_up("gene", &[], whole()).is_err());
    let not_lists = |key: &str| FrameError::NotAKey(FieldRef::new("T", key));
    let relation = read_at("T", &table, [("row", "r")]);
    assert_eq!(rejected("gene", &["name"], relation), not_lists("name"));
    let mut one_place = whole();
    let place = Subscript::Var("r".into());
    one_place.at.insert("t".into(), place.into());
    assert_eq!(rejected("gene", &["key"], one_place), not_lists("key"));
}

#[test]
fn a_row_is_found_by_its_whole_key_and_by_fields_of_the_rows() {
    let dataset = with_sites();
    let every = Places::Every(dataset.extent("col"));
    let part = ReadPart {
        frame: dataset.rows.clone(),
        fields: vec!["rid".into(), "gene".into()],
        nested: vec![],
    };
    let entries = ReadPart {
        frame: dataset.entries.clone(),
        fields: vec!["DP".into()],
        nested: vec![("col".into(), every)],
    };
    let f = Scheduled::read(&["row"], vec![part, entries]).unwrap();
    let sites = sites(&dataset);
    let looked_up = |asked: &str, key: &str| {
        let found = found_by(&sites, vec![FieldRef::new("F", asked)], &[key]);
        let inputs = vec![read_at("F", &f, [("row", "r"), ("col", "c")]), found];
        let depth = term([Expr::field("S", "depth")]);
        let new = vec![output("x", [("col", "c")], None, depth)];
        let row = [("row", "r")];
        Scheduled::statement(statement(Some("F"), ["r", "c"], inputs, row, new))
    };
    assert!(looked_up("rid", "pos").is_ok());
    let wrong_type = looked_up("gene", "pos").unwrap_err();
    assert!(
        matches!(wrong_type, FrameError::WrongKey { .. }),
        "{wrong_type:?}"
    );
    let not_the_key = looked_up("rid", "depth").unwrap_err();
    assert!(matches!(not_the_key, FrameError::NoKey(_)), "{not_the_key}");
    assert!(looked_up("rid", "none").is_err());
}

#[test]
fn a_group_is_numbered_by_its_key() {
    let dataset = stored();
    let part = ReadPart {
        frame: dataset.rows.clone(),
        fields: vec!["gene".into(), "AF".into()],
        nested: vec![],
    };
    let f = Scheduled::read(&["row"], vec![part]).unwrap();
    let grouped = |by: &str, aggregator: Option<&str>| {
        let af = term([Expr::field("F", "AF")]);
        let statement = ScheduledStatement {
            top: vec![(
                "row".into(),
                Target::Group(vec![("g".into(), FieldRef::new("F", by))]),
            )],
            ..statement(
                None,
                ["r"],
                vec![read_at("F", &f, [("row", "r")])],
                [],
                vec![output("x", [], aggregator, af)],
            )
        };
        Scheduled::statement(statement)
    };
    let groups = grouped("gene", Some("sum")).unwrap();
    let names = groups.layout().coordinates().into_iter();
    let names: Vec<Name> = names.map(|(name, _)| name).collect();
    assert_eq!(names, [Name::from("row g")]);
    let key = groups
        .fields()
        .iter()
        .find(|field| field.name == "g".into());
    assert_eq!(key.unwrap().stored, Stored::InKey);

    // Many rows may go to one group.
    assert!(grouped("gene", None).is_err());
    assert!(grouped("none", Some("sum")).is_err());
    let held = FrameError::HoldsAKey("row".into());
    let sorted = groups.sort(&["x".into()], "up").unwrap_err();
    assert_eq!(sorted, held);
    let known = Expr::apply("is_defined", [Expr::field(THIS, "x")]);
    let kept = groups.compact(&known, "up").unwrap();
    let up = Body::Index(Subscript::Through(FieldRef::new("K", "up")));
    let copied = Scheduled::statement(statement(
        None,
        ["r"],
        vec![read_at("K", &kept, [("row", "r")])],
        [("row", "r")],
        vec![output("up", [], None, up)],
    ));
    let held = FrameError::HoldsAKey("up".into());
    assert_eq!(copied.unwrap_err(), held);
}

#[test]
fn a_read_is_cut_by_rising_values_of_its_key() {
    let sites = sites(&with_sites());
    let number = |number| vec![Value::Int32(number)];
    let cut = |by: &[&str], at: Vec<Vec<Value>>| {
        let by = by.iter().map(|name| (*name).into()).collect();
        sites.cut(Cuts { by, at })
    };
    let read = cut(&["pos"], vec![number(1), number(3)]).unwrap();
    assert!(
        matches!(read.kind(), ScheduledKind::Read { cuts: Some(cuts), .. } if cuts.at.len() == 2)
    );
    assert!(cut(&["pos"], vec![]).is_ok());

    let bad = FrameError::BadCuts("row".into());
    let one = || vec![number(1)];
    let twice = vec![number(1), number(1)];
    let falls = vec![number(3), number(1)];
    let longer = vec![vec![Value::Int32(1), Value::NA]];
    for (by, at) in [
        (&["depth"][..], one()),
        (&["pos", "depth"], longer.clone()),
        (&[], vec![]),
        (&["pos"], twice),
        (&["pos"], falls),
        (&["pos"], longer),
    ] {
        assert_eq!(cut(by, at.clone()).unwrap_err(), bad, "{by:?} {at:?}");
    }
    let kept = Expr::apply("is_defined", [Expr::field(THIS, "depth")]);
    let kept = sites.compact(&kept, "up").unwrap();
    let cuts = Cuts {
        by: vec!["pos".into()],
        at: one(),
    };
    assert_eq!(kept.cut(cuts).unwrap_err(), FrameError::NotStored);
}

/// A list of the rows of a strip has places of its own, which are not the numbers that the calls have.
#[test]
fn a_place_in_a_strip_is_not_the_number_of_a_row() {
    let (dataset, calls, _) =
        dataset(&mut Choices::new(vec![4, 3])).with_variants(&mut Choices::new(vec![1, 2, 0, 3]));
    let read = |frame: &Frame, fields: &[&str]| {
        let (layout, _) = dataset.strips(frame).unwrap();
        Scheduled::strips(ReadStrips {
            frame: frame.clone(),
            fields: fields.iter().map(|name| (*name).into()).collect(),
            layout,
            counts: [("row".into(), 4), ("col".into(), 3)].into(),
            cuts: vec![],
        })
    };
    let rows = read(&dataset.rows, &["rid"]).unwrap();
    let at = Body::Index(Subscript::Var("r".into()));
    let lists = statement(
        None,
        ["st", "r"],
        vec![read_at("R", &rows, [("strip", "st"), ("row", "r")])],
        [("strip", "st")],
        vec![
            output("rid", [("row", "r")], None, term([Expr::field("R", "rid")])),
            output("at", [("row", "r")], None, at),
        ],
    );
    let lists = Scheduled::statement(lists).unwrap();
    let levels = lists.layout().fields.into_iter().map(|field| field.nested);
    for nested in levels {
        assert_eq!(nested, vec![("row".into(), Level::InBlock)]);
    }

    let calls = read(&calls, &["DP", "present"]).unwrap();
    let tile = |row: ScheduledSubscript, branches: [usize; 2]| {
        let mut of_calls = read_at("V", &calls, [("strip", "st"), ("col", "c")]);
        of_calls.at.insert("row".into(), row);
        let sent = |name: &str| Term {
            args: vec![Expr::field("V", name)],
            weight: Some(Expr::field("V", "present")),
        };
        let first = |name: &str, field: &str, count: usize| {
            let body = ScheduledBody::Branches(vec![sent(field); count]);
            output(name, [("row", "r"), ("col", "c")], Some("first"), body)
        };
        Scheduled::statement(ScheduledStatement {
            extends: Some("S".into()),
            vars: vec![
                ("st".into(), dimension(&lists, "strip")),
                ("r".into(), dimension(&lists, "row")),
                ("c".into(), dimension(&calls, "col")),
            ],
            inputs: vec![
                read_at("S", &lists, [("strip", "st"), ("row", "r")]),
                of_calls,
            ],
            top: vec![("strip".into(), Target::Var("st".into()))],
            outputs: vec![
                first("DP", "DP", branches[0]),
                first("exists", "present", branches[1]),
            ],
        })
    };
    let through = || ScheduledSubscript::Through(FieldRef::new("S", "at"));
    let made = tile(through(), [2, 2]).unwrap();
    let nested = &made.layout().fields[2].nested;
    let expected = [("row", Level::InBlock), ("col", Level::Dense)];
    assert_eq!(*nested, expected.map(|(role, level)| (role.into(), level)));
    assert_eq!(
        tile(ScheduledSubscript::Var("r".into()), [2, 2]).unwrap_err(),
        FrameError::TwoNumberings("r".into())
    );
    let one_less = tile(through(), [2, 1]).unwrap_err();
    assert_eq!(one_less, FrameError::WrongNumberOfValues);

    let missing = read(&dataset.rows, &["DP"]).unwrap_err();
    let unknown = TypeError::UnknownField(FieldRef::new(THIS, "DP"));
    assert_eq!(missing, FrameError::Type(unknown));
}

/// Both nested variables are places in a block, and the blocks are not coordinates of the entries.
#[test]
fn tiles_mean_the_entries_they_hold() {
    let dataset = stored();
    let part = ReadPart {
        frame: dataset.entries.clone(),
        fields: vec!["DP".into()],
        nested: vec![("col".into(), Places::Every(3))],
    };
    let entries = Scheduled::read(&["row"], vec![part]).unwrap();
    let tiles = Tiles {
        of: entries.clone(),
        fields: vec!["DP".into()],
        rows: 2,
        cols: 2,
    };
    let tiles = Scheduled::tiles(tiles, ["st", "cb"]).unwrap();
    let layout = tiles.layout();
    let blocks = ["st", "cb"].map(|role| (role.into(), Coord::Block));
    assert_eq!(layout.top, blocks);
    let nested = ["row", "col"].map(|role| (role.into(), Level::InBlock));
    assert_eq!(layout.fields[0].nested, nested);
    assert!(tiles.is_materialized() && !tiles.is_value());

    let read = |source: &_, frame: &_| dataset.read(source, frame);
    let [entries, tiles] = [entries, tiles].map(|frame| {
        let meaning = ScheduledAction::Collect(frame).meaning().unwrap();
        eval(&meaning, &read, OnError::Raise).unwrap()
    });
    assert_eq!(entries, tiles);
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
