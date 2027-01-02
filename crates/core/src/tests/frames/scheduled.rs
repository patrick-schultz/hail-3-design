//! What a scheduled frame may be made of.

use std::cell::Cell;

use proptest::prelude::*;

use crate::expr::{Expr, FieldRef, TypeError};
use crate::frames::{
    Body, Cuts, Dimension, FieldType, Frame, FrameError, Lookup, Places, ReadPart, ReadStrips,
    Scheduled, ScheduledAction, ScheduledBody, ScheduledInput, ScheduledKind, ScheduledStatement,
    ScheduledSubscript, SourceId, Subscript, THIS, Target, Term, Tiles,
};
use crate::layout::{Coord, Level, Rows, Stored, validate};
use crate::model::{ModelField, ModelFrame, OnError, eval, eval_in_blocks};
use crate::schedule::Metadata;
use crate::testing::frames::{Dataset, dataset, read_back_scheduled, term, weighted, with_sites};
use crate::testing::scheduled::{
    dimension, found_by, of_needed, output, read_at, scheduled_action, sites, statement,
};
use crate::testing::{Choices, generated};
use crate::types::{HailType, Name, Value};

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
    let cases = all.filter(&Expr::field(THIS, "is_case"), "up").unwrap();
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
        let fewer = cases.filter(&weighed, "up2").unwrap();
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
    let kept = f.filter(&common, "up").unwrap();
    assert_eq!(
        kept.field("DP").unwrap().nested,
        f.field("DP").unwrap().nested
    );
    let deep = Expr::apply("is_defined", [Expr::field(THIS, "DP")]);
    assert_eq!(
        f.filter(&deep, "up").unwrap_err(),
        TypeError::UnknownField(FieldRef::new(THIS, "DP")).into()
    );
}

/// What no line needs would be computed, and is not in the printout.
#[test]
fn an_input_or_a_subscript_that_no_line_needs_is_an_error() {
    let dataset = stored();
    let all = columns(&dataset).all;
    let f = entries(&dataset, Places::Every(dataset.extent("col"))).unwrap();
    let col = [("col", "c")];
    let w = output("w", col, None, term([Expr::field("C", "w")]));
    let k = statement(None, ["c"], vec![read_at("C", &all, col)], [], vec![w]);
    let k = Scheduled::statement(k).unwrap().materialize();

    // `F + { x[r] <- sum(…) }`
    let sum_of = |of: Expr, inputs| {
        let sum = output("x", [], Some("sum"), term([of]));
        let sum = statement(Some("F"), ["r", "c"], inputs, [("row", "r")], vec![sum]);
        Scheduled::statement(sum)
    };
    let on_rows = read_at("F", &f, [("row", "r")]);
    let on_entries = read_at("F", &f, [("row", "r"), ("col", "c")]);
    let of_cols = read_at("K", &k, col);
    let (w, dp) = (Expr::field("K", "w"), Expr::field("F", "DP"));
    assert!(sum_of(w.clone(), vec![on_rows, of_cols.clone()]).is_ok());
    assert!(sum_of(dp.clone(), vec![on_entries.clone()]).is_ok());
    let unread = FrameError::InputNotRead("K".into());
    let found = sum_of(dp, vec![on_entries.clone(), of_cols.clone()]);
    assert_eq!(found.unwrap_err(), unread);
    let unread = FrameError::SubscriptNotRead {
        input: "F".into(),
        role: "col".into(),
    };
    let found = sum_of(w, vec![on_entries, of_cols]);
    assert_eq!(found.unwrap_err(), unread);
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

    let named = |name: &str, asked: &str, key: &[&str], into: ScheduledInput| {
        let lookup = Lookup {
            at: key.iter().map(|_| FieldRef::new("R", asked)).collect(),
            key: key.iter().map(|name| FieldRef::new("T", name)).collect(),
        };
        let found = output(name, [], None, ScheduledBody::Lookup(lookup));
        let row = [("row", "r")];
        let read = into.at.keys().next();
        let place = read.map(|role| ("t".into(), dimension(&into.frame, role)));
        let inputs = vec![read_at("R", &rows, row), into];
        let mut found = statement(Some("R"), ["r"], inputs, row, vec![found]);
        found.vars.extend(place);
        Scheduled::statement(found)
    };
    let looked_up = |asked: &str, key: &[&str], into| named("at", asked, key, into);
    let whole = || read_at("T", &lists, []);
    let found = looked_up("gene", &["key"], whole()).unwrap();
    let at = found.field("at").unwrap();
    assert!(matches!(&at.ty, FieldType::Index(ty) if ty.into == dimension(&lists, "t")));

    // What is asked for has this name in the frame that the Lookup means, unless it is taken.
    assert!(named("key_0", "gene", &["key"], whole()).is_ok());

    let rejected = |asked, key: &[&str], into| looked_up(asked, key, into).unwrap_err();
    let not_the_key = rejected("gene", &["name"], whole());
    assert!(matches!(not_the_key, FrameError::NoKey(_)), "{not_the_key}");
    let wrong_type = rejected("rid", &["key"], whole());
    assert!(matches!(wrong_type, FrameError::WrongKey { .. }));
    assert!(looked_up("gene", &[], whole()).is_err());
    let not_lists = |key: &str| FrameError::NotAKey(FieldRef::new("T", key));
    let relation = read_at("T", &table, [("row", "t")]);
    assert_eq!(rejected("gene", &["name"], relation), not_lists("name"));
    let one_place = read_at("T", &lists, [("t", "t")]);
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
    let kept = groups.filter(&known, "up").unwrap();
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
    let kept = sites.filter(&kept, "up").unwrap();
    let cuts = Cuts {
        by: vec!["pos".into()],
        at: one(),
    };
    assert_eq!(kept.cut(cuts).unwrap_err(), FrameError::NotStored);
}

/// A dataset with calls and reference data.
fn variants() -> (Dataset, Frame, Frame) {
    dataset(&mut Choices::new(vec![4, 3])).with_variants(&mut Choices::new(vec![1, 2, 0, 3]))
}

fn read_strips(dataset: &Dataset, frame: &Frame, fields: &[&str]) -> Result<Scheduled, FrameError> {
    let (layout, _) = dataset.strips(frame).unwrap();
    Scheduled::strips(ReadStrips {
        frame: frame.clone(),
        fields: fields.iter().map(|name| (*name).into()).collect(),
        layout,
        counts: [("row".into(), 4), ("col".into(), 3)].into(),
        cuts: vec![],
    })
}

const IN_STRIP: [(&str, &str); 2] = [("strip", "st"), ("row", "r")];

/// `S.rid[st][r] = R.rid[st, r]`, and `S.own` holds the places.
fn rows_in_lists(dataset: &Dataset) -> Scheduled {
    let rows = read_strips(dataset, &dataset.rows, &["rid"]).unwrap();
    let own = Body::Index(Subscript::Var("r".into()));
    let row = [("row", "r")];
    let lists = statement(
        None,
        ["st", "r"],
        vec![read_at("R", &rows, IN_STRIP)],
        [("strip", "st")],
        vec![
            output("rid", row, None, term([Expr::field("R", "rid")])),
            output("own", row, None, own),
        ],
    );
    Scheduled::statement(lists).unwrap()
}

/// The lists of the rows of a strip have the numbers of those next to them, which are those that the calls have.
#[test]
fn rows_in_lists_keep_the_numbers_that_the_calls_have() {
    let (dataset, calls, _) = variants();
    let read = |frame: &Frame, fields: &[&str]| read_strips(&dataset, frame, fields);
    let lists = rows_in_lists(&dataset);
    let levels = lists.layout().fields.into_iter().map(|field| field.nested);
    for nested in levels {
        assert_eq!(nested, vec![("row".into(), Level::Numbered(Coord::Flat))]);
    }

    let calls = read(&calls, &["DP", "present"]).unwrap();
    let tile = |row: ScheduledSubscript, branches: [usize; 2]| {
        let mut of_calls = read_at("V", &calls, [("strip", "st"), ("col", "c")]);
        of_calls.at.insert("row".into(), row);
        let sent = |name: &str| Term {
            weight: Some(Expr::field("V", "present")),
            ..Term::value(Expr::field("V", name))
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
    // Where the rows are, or through an index field that holds the same.
    let through = |at: &str| ScheduledSubscript::Through(FieldRef::new("S", at));
    assert!(tile(through("own"), [2, 2]).is_ok());
    let here = || ScheduledSubscript::Var("r".into());
    let made = tile(here(), [2, 2]).unwrap();
    let nested = &made.layout().fields[2].nested;
    let expected = [("row", Level::Numbered(Coord::Flat)), ("col", Level::Dense)];
    assert_eq!(*nested, expected.map(|(role, level)| (role.into(), level)));
    // One line can write a field, and two another.
    assert!(tile(here(), [2, 1]).is_ok());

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
    let blocks = ["st", "cb"].map(|role| (role.into(), Coord::Position));
    assert_eq!(layout.top, blocks);
    let nested = ["row", "col"].map(|role| (role.into(), Level::Dense));
    assert_eq!(layout.fields[0].nested, nested);
    assert!(tiles.is_materialized() && !tiles.is_value());
    let [row, col] = ["row", "col"].map(|role| dimension(&tiles, role));
    let [of_row, of_col] = ["row", "col"].map(|role| dimension(&entries, role));
    assert_eq!([row.flat(), col.flat()], [&of_row, &of_col]);
    let [st, cb] = ["st", "cb"].map(|role| dimension(&tiles, role));
    assert!(st.is_counted() && !cb.is_counted());
    let printed = format!("{tiles} is {tiles:?}");
    assert_eq!(
        printed,
        "[st, cb] {DP[row, col]} is [st, cb] {DP[row in st, col in cb]}"
    );

    let read = |source: &_, frame: &_| dataset.read(source, frame);
    let [entries, tiles] = [entries, tiles].map(|frame| {
        let meaning = ScheduledAction::Collect(frame).meaning().unwrap();
        eval(&meaning, &read, OnError::Raise).unwrap()
    });
    assert_eq!(entries, tiles);
}

/// Every frame, statement and output has the places of a block with the block that they are in.
#[test]
fn places_in_a_block_stay_with_the_block() {
    let (dataset, calls, blocks) = variants();
    let sites = read_strips(&dataset, &dataset.rows, &["rid"]).unwrap();
    let calls = read_strips(&dataset, &calls, &["DP", "present"]).unwrap();
    let blocks = read_strips(&dataset, &blocks, &["DP", "covered"]).unwrap();
    let lists = rows_in_lists(&dataset);
    let strip = [Name::from("strip")];
    for frame in [&sites, &calls, &lists] {
        assert_eq!(frame.depends_on("row"), strip);
        assert_eq!(frame.depends_on("strip"), []);
        // One grid of the dataset, however it is read.
        assert_eq!(dimension(frame, "row"), dimension(&sites, "row"));
        assert_eq!(dimension(frame, "strip"), dimension(&blocks, "strip"));
    }
    assert_eq!(blocks.depends_on("genome"), strip);
    assert_eq!(calls.depends_on("col"), []);
    assert_ne!(dimension(&blocks, "genome"), dimension(&sites, "row"));

    let sum = |frame: &Scheduled, field: &str, top: &[(&str, &str)], nested: Option<&str>| {
        let mut new = output("x", [], Some("sum"), term([Expr::field("F", field)]));
        new.nested
            .extend(nested.map(|var| ("row".into(), var.into())));
        let inputs = vec![read_at("F", frame, IN_STRIP)];
        let mut sum = statement(None, ["st", "r"], inputs, [], vec![new]);
        for (role, var) in top {
            sum.top.push(((*role).into(), Target::Var((*var).into())));
        }
        Scheduled::statement(sum)
    };
    let apart = FrameError::NotInItsBlock("row".into());
    assert_eq!(sum(&lists, "rid", &[], Some("r")).unwrap_err(), apart);
    assert_eq!(
        sum(&sites, "rid", &[("row", "r")], None).unwrap_err(),
        apart
    );
    let inside_out = [("row", "r"), ("strip", "st")];
    assert_eq!(sum(&sites, "rid", &inside_out, None).unwrap_err(), apart);
    let both = sum(&sites, "rid", &IN_STRIP, None).unwrap();
    assert_eq!(both.depends_on("row"), strip);
    // A strip by itself has no places.
    let of_strip = sum(&sites, "rid", &IN_STRIP[..1], None).unwrap();
    assert!(of_strip.depends_on("strip").is_empty() && of_strip.top().len() == 1);

    // A place that is read without its block, or in another one, or as a row of the dataset.
    let two = |first: &[(&str, &str)], second: (&Scheduled, &[(&str, &str)])| {
        let mut inputs = vec![read_at("F", &lists, []), read_at("G", second.0, [])];
        for (input, at) in inputs.iter_mut().zip([first, second.1]) {
            for (role, var) in at {
                let var = ScheduledSubscript::Var((*var).into());
                input.at.insert((*role).into(), var);
            }
        }
        let count = output("n", [], Some("count"), term([]));
        let over = |role| dimension(&lists, role);
        let vars = [
            ("st", over("strip")),
            ("st2", over("strip")),
            ("r", over("row")),
        ];
        Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vars.map(|(var, over)| (var.into(), over)).into(),
            inputs,
            top: vec![],
            outputs: vec![count],
        })
    };
    let other = [("strip", "st2"), ("row", "r")];
    assert_eq!(
        two(&IN_STRIP, (&lists, &other)).unwrap_err(),
        FrameError::TwoBlocks("r".into())
    );
    assert_eq!(two(&IN_STRIP, (&lists, &other[1..])).unwrap_err(), apart);
    let part = ReadPart {
        frame: dataset.rows.clone(),
        fields: vec!["rid".into()],
        nested: vec![],
    };
    let flat = Scheduled::read(&["row"], vec![part]).unwrap();
    assert!(matches!(
        two(&IN_STRIP, (&flat, &other[1..])),
        Err(FrameError::WrongDimension { .. })
    ));

    let moved = FrameError::BlocksMoved("row".into());
    let first = Expr::Literal(HailType::Bool, Value::Bool(true));
    assert_eq!(lists.filter(&first, "up").unwrap_err(), moved);
    assert_eq!(lists.sort(&[], "up").unwrap_err(), moved);
}

/// `F.rid[(st, r)] = S.rid[st][r]`: a row for each place in the blocks, if the lists have their numbers.
#[test]
fn a_block_and_a_place_in_it_are_a_row() {
    let (dataset, ..) = variants();
    let lists = rows_in_lists(&dataset);
    let opened = |to: Target| {
        let inputs = vec![read_at("S", &lists, IN_STRIP)];
        let rid = output("rid", [], None, term([Expr::field("S", "rid")]));
        let mut opened = statement(None, ["st", "r"], inputs, [], vec![rid]);
        opened.top.push(("row".into(), to));
        Scheduled::statement(opened)
    };
    let flat = |block: &str, place: &str| Target::Flat {
        block: block.into(),
        place: place.into(),
    };
    let rows = opened(flat("st", "r")).unwrap();
    assert_eq!(
        dimension(&rows, "row"),
        dimension(&lists, "row").flat().clone()
    );
    assert!(rows.depends_on("row").is_empty());
    assert_eq!(rows.top()[0].coord, Coord::Position);
    assert_eq!(rows.layout().rows, Rows::Every);
    assert_eq!(
        opened(flat("r", "st")).unwrap_err(),
        FrameError::NotInItsBlock("st".into())
    );
    // Places say which row only with the strip.
    let own = Target::Through(FieldRef::new("S", "own"));
    assert_eq!(
        opened(own).unwrap_err(),
        FrameError::NotInItsBlock("row".into())
    );

    let read = |source: &_, frame: &_| dataset.read(source, frame);
    let meaning = ScheduledAction::Collect(rows).meaning().unwrap();
    let found = eval(&meaning, &read, OnError::Raise).unwrap();
    let stored = dataset.read(
        &SourceId {
            path: "mt".into(),
            version: "1".into(),
        },
        &"R".into(),
    );
    assert_eq!(found.fields["rid"], stored.fields["rid"]);

    // The places of a tile are numbered from 0, and nothing says which rows they are.
    let tiles = entry_tiles(&dataset, [2, 2]);
    let vars = TILE.map(|(role, var)| (var.into(), dimension(&tiles, role)));
    let sum = output("y", [], Some("sum"), term([Expr::field("T", "y")]));
    let made = Scheduled::statement(ScheduledStatement {
        extends: None,
        vars: vars.into(),
        inputs: vec![read_at("T", &tiles, TILE)],
        top: vec![("row".into(), flat("st", "r"))],
        outputs: vec![sum],
    });
    assert_eq!(made.unwrap_err(), FrameError::NotNumbered("r".into()));
}

const TILE: [(&str, &str); 4] = [("st", "st"), ("cb", "cb"), ("row", "r"), ("col", "c")];

/// Entries of a dataset stored as tiles of this size, with `y` as the only field.
fn entry_tiles(dataset: &Dataset, [rows, cols]: [usize; 2]) -> Scheduled {
    let part = ReadPart {
        frame: dataset.entries.clone(),
        fields: vec!["y".into()],
        nested: vec![("col".into(), Places::Every(dataset.extent("col")))],
    };
    let tiles = Tiles {
        of: Scheduled::read(&["row"], vec![part]).unwrap(),
        fields: vec!["y".into()],
        rows,
        cols,
    };
    Scheduled::tiles(tiles, ["st", "cb"]).unwrap()
}

/// `P.x[(st,) cb, cb2][c, c2] += sum(G.y[st, cb][r, c] * G.y[st, cb2][r, c2]) over (st,) r`, the product of
/// the entries with themselves, for all the strips or for each.
fn product(tiles: &Scheduled, of_each_strip: bool) -> Scheduled {
    let other = [("st", "st"), ("cb", "cb2"), ("row", "r"), ("col", "c2")];
    let y = |input| Expr::apply("coalesce", [Expr::field(input, "y"), float(0.0)]);
    let xy = term([Expr::apply("*", [y("G"), y("H")])]);
    let nested = [("col", "c"), ("col2", "c2")];
    let blocks = [("cb", "cb"), ("cb2", "cb2")];
    let inputs = vec![read_at("G", tiles, TILE), read_at("H", tiles, other)];
    let vars = ["st", "cb", "cb2", "r", "c", "c2"];
    let mut product = statement(
        None,
        vars,
        inputs,
        blocks,
        vec![output("x", nested, Some("sum"), xy)],
    );
    if of_each_strip {
        product
            .top
            .insert(0, ("st".into(), Target::Var("st".into())));
    }
    Scheduled::statement(product).unwrap()
}

fn float(x: f64) -> Expr {
    Expr::Literal(HailType::Float64, Value::Float64(x))
}

/// Both nested roles are over the places of one grid, and each is in a block of its own.
#[test]
fn two_places_of_one_grid_are_each_in_a_block() {
    let tiles = entry_tiles(&stored(), [2, 2]);
    let product = product(&tiles, false);
    let [c, c2] = ["col", "col2"].map(|role| dimension(&product, role));
    assert_eq!(c, c2);
    assert_eq!(product.depends_on("col"), [Name::from("cb")]);
    assert_eq!(product.depends_on("col2"), [Name::from("cb2")]);
    assert_eq!(
        format!("{product:?}"),
        "[cb, cb2] {x[col in cb, col2 in cb2]}"
    );

    // One name is not for places in both.
    let one = output("z", [("col", "c2")], None, term([Expr::field("P", "x")]));
    let at = [("cb", "cb"), ("cb2", "cb2"), ("col", "c"), ("col2", "c2")];
    let blocks = [("cb", "cb"), ("cb2", "cb2")];
    let vars = ["cb", "cb2", "c", "c2"];
    let mut renamed = statement(
        Some("P"),
        vars,
        vec![read_at("P", &product, at)],
        blocks,
        vec![one],
    );
    renamed.outputs[0].aggregator = Some("sum".into());
    let error = Scheduled::statement(renamed).unwrap_err();
    assert_eq!(error, FrameError::TwoBlocks("col".into()));

    // Two variables cannot both be places of the strip.
    let twice = [("st", "st"), ("cb", "cb"), ("row", "r2"), ("col", "c")];
    let count = output("n", [], Some("count"), term([]));
    let inputs = vec![read_at("G", &tiles, TILE), read_at("H", &tiles, twice)];
    let pairs = statement(None, ["st", "cb", "r", "r2", "c"], inputs, [], vec![count]);
    let error = Scheduled::statement(pairs).unwrap_err();
    assert_eq!(error, FrameError::PlacesOfOneBlock("st".into()));
}

/// A size for each variable over blocks, and for no other. What they are changes nothing that is meant.
#[test]
fn boxes_have_a_size_for_each_variable_over_blocks() {
    let dataset = stored();
    let tiles = entry_tiles(&dataset, [2, 2]);
    let product = product(&tiles, false);
    let sizes = |sizes: &[(&str, usize)]| -> Vec<(Name, usize)> {
        let sizes = sizes.iter();
        sizes.map(|(var, size)| ((*var).into(), *size)).collect()
    };
    let whole = sizes(&[("cb", 2), ("cb2", 1), ("st", 32)]);
    let boxed = product.in_boxes(&whole).unwrap();
    assert_eq!(boxed.boxes(), Some(&whole[..]));
    assert_eq!(product.boxes(), None);
    let printed = ScheduledAction::Collect(boxed.clone()).to_string();
    let mark = "} boxes (cb: 2, cb2: 1, st: 32)\n";
    assert!(printed.contains(mark), "{printed}");
    let [plain, boxed] = [product.clone(), boxed].map(|frame| {
        let action = ScheduledAction::Collect(frame);
        in_strips(&dataset, &action, &[])
    });
    assert_eq!(plain, boxed);

    for bad in [
        &[][..],
        &[("cb", 2), ("cb2", 1)],
        &[("cb", 2), ("cb2", 1), ("st", 0)],
        &[("cb", 2), ("cb2", 1), ("st", 1), ("r", 1)],
        &[("cb", 2), ("cb2", 1), ("st", 1), ("st", 1)],
    ] {
        let error = product.in_boxes(&sizes(bad)).unwrap_err();
        assert!(matches!(error, FrameError::BadBoxes(_)), "{error}");
    }
    let of_rows = rows_in_lists(&variants().0);
    for frame in [&tiles, &of_rows] {
        assert!(matches!(
            frame.in_boxes(&whole),
            Err(FrameError::BadBoxes(_))
        ));
    }
}

/// The rows that are left out are those that a weight lets nothing through to, so what is meant stays.
#[test]
fn rows_are_left_out_by_a_weight_along_the_rows() {
    let dataset = stored();
    let tiles = entry_tiles(&dataset, [2, 2]);
    let grid = dimension(&tiles, "col").grid().unwrap().clone();
    let numbers = Scheduled::blocks(&grid).unwrap();
    let number = |input, var| read_at(input, &numbers, [("col", var)]);
    let in_order = Expr::apply("<=", [Expr::field("A", "i"), Expr::field("B", "i")]);
    let changed = |change: &dyn Fn(&mut ScheduledStatement<Expr>)| {
        let other = [("st", "st"), ("cb", "cb2"), ("row", "r"), ("col", "c2")];
        let inputs = vec![
            read_at("G", &tiles, TILE),
            read_at("H", &tiles, other),
            number("A", "cb"),
            number("B", "cb2"),
        ];
        let y = |input| Expr::apply("coalesce", [Expr::field(input, "y"), float(0.0)]);
        let nested = [("col", "c"), ("col2", "c2")];
        let xy = weighted([y("G"), y("H")], in_order.clone());
        let blocks = [("cb", "cb"), ("cb2", "cb2")];
        let vars = ["st", "cb", "cb2", "r", "c", "c2"];
        let outputs = vec![output("x", nested, Some("dot"), xy)];
        let mut half = statement(None, vars, inputs, blocks, outputs);
        change(&mut half);
        of_needed(half).unwrap()
    };
    let every = changed(&|_| {});
    let half = every.leave_out().unwrap();
    assert!(every.left_by().is_none() && half.left_by().is_some());
    let fills = [&every, &half].map(|frame| frame.fill(&"x".into()));
    assert_eq!(fills, [None, Some(&Value::Float64(0.0))]);
    let layout = half.layout();
    assert_eq!(
        (layout.rows, layout.fields[0].fill.as_ref()),
        (Rows::Some, fills[1])
    );
    assert_eq!(validate(&layout), Ok(()));

    let action = ScheduledAction::Collect(half.clone());
    let printed = action.to_string();
    assert!(
        printed.contains("  where B.i[cb] <= B.i[cb2]  fill 0.0\n"),
        "{printed}"
    );
    // The first two columns are a block, and the others are one: one corner is left out.
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    let split = |_: &Dimension, blocks: &Dimension, _| match blocks.is_counted() {
        true => vec![],
        false => vec![2],
    };
    let cells = |frame: &Scheduled| {
        let meaning = ScheduledAction::Collect(frame.clone()).meaning().unwrap();
        let found = eval_in_blocks(&meaning, &read, &split, OnError::Raise).unwrap();
        let ModelField::Values(cells) = found.fields["x"].clone() else {
            panic!("they are values")
        };
        (found.extents["col"], cells)
    };
    let ((count, whole), (_, half_of)) = (cells(&product(&tiles, false)), cells(&half));
    assert!(count > 2);
    for (i, (whole, half)) in whole.iter().zip(half_of).enumerate() {
        let is_there = i / count / 2 <= i % count / 2;
        let expected = if is_there {
            whole.clone()
        } else {
            Value::Float64(0.0)
        };
        assert_eq!(half, expected, "{i}");
    }

    let along_rows = changed(&|half| {
        let there = Expr::apply("is_defined", [Expr::field("G", "y")]);
        let ScheduledBody::Term(term) = &mut half.outputs[0].body else {
            unreachable!("it has one term")
        };
        term.weight = Some(there);
    });
    let with_none = changed(&|half| {
        let mut other = half.outputs[0].clone();
        other.name = "z".into();
        if let ScheduledBody::Term(term) = &mut other.body {
            term.weight = None;
        }
        half.outputs.push(other);
    });
    for frame in [&along_rows, &with_none, &product(&tiles, false), &tiles] {
        assert_eq!(frame.leave_out().unwrap_err(), FrameError::NoRowsToLeaveOut);
    }
    let strips = dimension(&tiles, "row").grid().unwrap().clone();
    assert!(matches!(
        Scheduled::blocks(&strips),
        Err(FrameError::DependsOnRun(_))
    ));
}

/// Places where the strips could start: in order, and perhaps with none in one.
fn starts(choices: &mut Choices, count: usize) -> Vec<usize> {
    let strips = 1 + choices.below(4);
    let mut starts: Vec<usize> = (0..strips).map(|_| choices.below(count + 1)).collect();
    starts.sort_unstable();
    starts
}

/// What an action gives if the dimensions that are cut are cut here. Only the rows are by how they arrive.
fn in_strips(dataset: &Dataset, action: &ScheduledAction, starts: &[usize]) -> ModelFrame {
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    let split = |_: &Dimension, blocks: &Dimension, _| match blocks.is_counted() {
        true => starts.to_vec(),
        false => vec![],
    };
    eval_in_blocks(&action.meaning().unwrap(), &read, &split, OnError::Raise).unwrap()
}

/// One of the ways that a result comes from the strips of stored tiles, with the strips added up at the end.
fn from_strips(choices: &mut Choices, dataset: &Dataset) -> ScheduledAction {
    let size = [1 + choices.below(4), 1 + choices.below(4)];
    let tiles = entry_tiles(dataset, size);
    let sum = |field: &str| term([Expr::field("P", field)]);
    let result = match choices.below(3) {
        // A product of all the strips, or one for each.
        0 => product(&tiles, false),
        1 => {
            let of_strips = product(&tiles, true);
            let vars = ["st", "cb", "cb2", "c", "c2"];
            let roles = ["st", "cb", "cb2", "col", "col2"];
            let mut read = read_at("P", &of_strips, []);
            for (role, var) in roles.into_iter().zip(vars) {
                read.at
                    .insert(role.into(), ScheduledSubscript::Var(var.into()));
            }
            let blocks = [("cb", "cb"), ("cb2", "cb2")];
            let nested = [("col", "c"), ("col2", "c2")];
            let new = output("x", nested, Some("sum"), sum("x"));
            Scheduled::statement(statement(None, vars, vec![read], blocks, vec![new])).unwrap()
        }
        // The number of entries and their sum, for each strip and then for each column.
        _ => {
            let vars = ["st", "cb", "r", "c"];
            let known = Expr::apply("is_defined", [Expr::field("G", "y")]);
            let count = Body::Term(Term {
                weight: Some(known.clone()),
                ..Term::of(vec![])
            });
            let y = Body::Term(Term {
                weight: Some(known),
                ..Term::value(Expr::field("G", "y"))
            });
            let col = [("col", "c")];
            let new = vec![
                output("n", col, Some("count"), count),
                output("y", col, Some("sum"), y),
            ];
            let top = [("st", "st"), ("cb", "cb")];
            let inputs = vec![read_at("G", &tiles, TILE)];
            let of_strips = Scheduled::statement(statement(None, vars, inputs, top, new)).unwrap();
            let at = [("st", "st"), ("cb", "cb"), ("col", "c")];
            let new = ["n", "y"].map(|name| output(name, col, Some("sum"), sum(name)));
            let inputs = vec![read_at("P", &of_strips, at)];
            let vars = ["st", "cb", "c"];
            Scheduled::statement(statement(None, vars, inputs, [("cb", "cb")], new.into())).unwrap()
        }
    };
    ScheduledAction::Collect(result)
}

/// Where the rows are cut depends on how many each partition has.
#[test]
fn a_result_is_the_same_however_the_strips_are_cut() {
    let several = Cell::new(0);
    let programs = generated(700, |c| {
        let dataset = dataset(c);
        let action = from_strips(c, &dataset);
        let starts = starts(c, dataset.extent("row"));
        (dataset, action, starts)
    });
    proptest!(ProptestConfig::with_cases(300), |((dataset, action, starts) in programs)| {
        let expected = in_strips(&dataset, &action, &[]);
        prop_assert_eq!(in_strips(&dataset, &action, &starts), expected.clone(), "{} at {:?}", action, starts);
        let again = read_back_scheduled(&action, &dataset.stored_frames());
        let again = again.map_err(TestCaseError::fail)?;
        prop_assert_eq!(in_strips(&dataset, &again, &starts), expected, "{}", action);
        let mut cut = starts.clone();
        cut.dedup();
        cut.retain(|start| (1..dataset.extent("row")).contains(start));
        several.set(several.get() + usize::from(!cut.is_empty() && dataset.extent("col") > 0));
    });
    // About 120 on average, so only a change to the generators gives this few.
    assert!(several.get() > 70, "{} in several strips", several.get());
}

/// The law can fail: the most rows of a strip are a number that no row has a part in by itself. A result for
/// each strip is an error before it runs.
#[test]
fn what_depends_on_the_strip_of_a_row_is_not_the_same_however_they_are_cut() {
    let dataset = stored();
    let tiles = entry_tiles(&dataset, [2, 5]);
    let count = output("n", [], Some("count"), term([]));
    let inputs = vec![read_at("G", &tiles, TILE)];
    let vars = ["st", "cb", "r", "c"];
    let of_strips =
        Scheduled::statement(statement(None, vars, inputs, [("st", "st")], vec![count]));
    let of_strips = of_strips.unwrap();
    let error = ScheduledAction::Collect(of_strips.clone()).meaning();
    assert_eq!(error.unwrap_err(), FrameError::DependsOnRun("st".into()));

    let squared = |of: &Scheduled| {
        let n = || Expr::field("P", "n");
        let squared = output("x", [], Some("sum"), term([Expr::apply("*", [n(), n()])]));
        let inputs = vec![read_at("P", of, [("st", "st")])];
        Scheduled::statement(statement(None, ["st"], inputs, [], vec![squared])).unwrap()
    };
    // The number of the strip again at each of its entries, which adds up to the same.
    let again = {
        let of_strip = output("x", [], Some("sum"), term([Expr::field("P", "n")]));
        let inputs = vec![
            read_at("G", &tiles, TILE),
            read_at("P", &of_strips, [("st", "st")]),
        ];
        Scheduled::statement(statement(None, vars, inputs, [], vec![of_strip])).unwrap()
    };
    for result in [squared(&of_strips), again] {
        let action = ScheduledAction::Collect(result);
        let x = |starts: &[usize]| in_strips(&dataset, &action, starts).fields["x"].clone();
        // Three columns of four rows, and of two and two.
        assert_eq!(x(&[]), ModelField::Values(vec![Value::Int64(144)]));
        assert_eq!(x(&[2]), ModelField::Values(vec![Value::Int64(72)]));
    }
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
        let found = eval(&meaning, &read, OnError::Raise).unwrap();
        // And it can be read from what it prints.
        let again = read_back_scheduled(&action, &dataset.stored_frames());
        let again = again.map_err(TestCaseError::fail)?.meaning().unwrap();
        prop_assert_eq!(eval(&again, &read, OnError::Raise).unwrap(), found, "{}", action);
    }
}
