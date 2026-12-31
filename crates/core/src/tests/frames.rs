//! For each typing rule, a construction it accepts and one it rejects. When two
//! dimensions are the same. How an action prints.

mod ragged;
mod scheduled;
mod text;

use std::collections::HashSet;

use proptest::prelude::*;

use crate::expr::{Expr, FieldRef, TypeError};
use crate::frames::{
    Action, BLOCK, Body, Clause, Dimension, DimensionKind, Domain, FieldType, Frame, FrameError,
    FrameKind, Grid, Key, NUMBER, SourceId, Statement, Subscript,
};
use crate::testing::frames::{
    Dataset, action, at, dataset, dimension, input, statement, term, through, var, weighted,
};
use crate::testing::{Choices, generated, sparse};
use crate::types::{HailType, Name, Value};

fn stored() -> Dataset {
    dataset(&mut Choices::new(vec![]))
}

fn cases(dataset: &Dataset) -> Frame {
    dataset
        .cols
        .filter(&Expr::field("this", "is_case"), "up")
        .unwrap()
}

/// `x[r, c1] = E.DP[r, C1.up[c1]]`, which uses most of the rules.
fn gather(dataset: &Dataset) -> Statement<Expr> {
    gather_at(dataset, &cases(dataset))
}

fn gather_at(dataset: &Dataset, cases: &Frame) -> Statement<Expr> {
    statement(
        [
            ("r", dimension(&dataset.rows, "row")),
            ("c1", dimension(cases, "col")),
        ],
        vec![
            input(
                "E",
                &dataset.entries,
                [("row", var("r")), ("col", through("C1", "up"))],
            ),
            input("C1", cases, [("col", var("c1"))]),
        ],
        at([("row", var("r")), ("col", var("c1"))]),
        [("x", None, term([Expr::field("E", "DP")]))],
    )
}

/// `x[c] += sum(E.DP[r, c])`.
fn reduction(dataset: &Dataset) -> Statement<Expr> {
    statement(
        [
            ("r", dimension(&dataset.rows, "row")),
            ("c", dimension(&dataset.cols, "col")),
        ],
        vec![input(
            "E",
            &dataset.entries,
            [("row", var("r")), ("col", var("c"))],
        )],
        at([("col", var("c"))]),
        [("x", Some("sum"), term([Expr::field("E", "DP")]))],
    )
}

fn rejected(statement: Statement<Expr>) -> FrameError {
    Frame::index(statement).unwrap_err()
}

#[test]
fn a_gather_and_a_reduction_are_accepted() {
    let dataset = stored();
    let cases = cases(&dataset);
    let gathered = Frame::index(gather_at(&dataset, &cases)).unwrap();
    assert_eq!(
        gathered.field("x"),
        Some(&FieldType::Value(HailType::Int32))
    );
    assert_eq!(gathered.roles()["col"], dimension(&cases, "col"));
    let reduced = Frame::index(reduction(&dataset)).unwrap();
    assert_eq!(reduced.field("x"), Some(&FieldType::Value(HailType::Int64)));
    assert_eq!(reduced.roles().len(), 1);
}

#[test]
fn every_role_of_an_input_needs_a_subscript_over_its_dimension() {
    let dataset = stored();
    let subscript = |role: &str, subscript: Option<Subscript>| {
        let mut statement = gather(&dataset);
        let at = &mut statement.outputs[0].lines[0].over.inputs[0].at;
        match subscript {
            Some(subscript) => at.insert(role.into(), subscript),
            None => at.remove(role),
        };
        rejected(statement)
    };
    assert_eq!(
        subscript("row", None),
        FrameError::MissingSubscript {
            input: "E".into(),
            role: "row".into()
        }
    );
    assert_eq!(
        subscript("gene", Some(var("r"))),
        FrameError::UnknownRole {
            input: "E".into(),
            role: "gene".into()
        }
    );
    // The filtered columns are not the stored ones, though both are labelled `col`.
    assert_eq!(
        subscript("col", Some(var("c1"))),
        FrameError::WrongDimension {
            subscript: "c1".into(),
            role: "col".into(),
            expected: "col".into(),
            found: "col".into()
        }
    );
    assert_eq!(
        subscript("row", Some(var("q"))),
        FrameError::UnknownVariable("q".into())
    );
}

#[test]
fn a_subscript_goes_through_an_index_field_of_another_input() {
    let dataset = stored();
    let column = |subscript: Subscript| {
        let mut statement = gather(&dataset);
        let entries = &mut statement.outputs[0].lines[0].over.inputs[0];
        entries.at.insert("col".into(), subscript);
        rejected(statement)
    };
    assert_eq!(
        column(through("C1", "s")),
        FrameError::NotAnIndexField(FieldRef::new("C1", "s"))
    );
    assert_eq!(
        column(through("C2", "up")),
        FrameError::UnknownInput("C2".into())
    );
}

#[test]
fn an_index_field_is_not_a_value() {
    let mut statement = gather(&stored());
    statement.outputs[0].lines[0].value =
        term([Expr::apply("is_defined", [Expr::field("C1", "up")])]);
    assert_eq!(
        rejected(statement),
        FrameError::IndexFieldAsValue(FieldRef::new("C1", "up"))
    );
}

#[test]
fn an_output_that_holds_a_subscript_is_an_index_field() {
    let dataset = stored();
    let cases = cases(&dataset);
    let held = |aggregator, clauses: &[&str], subscript| {
        let mut statement = gather_at(&dataset, &cases);
        statement.outputs[0].aggregator = aggregator;
        let line = &mut statement.outputs[0].lines[0];
        line.value = Body::Index(subscript);
        for var in clauses {
            line.over.clauses.push(((*var).into(), Clause::Reduce));
            line.over.to.remove(if *var == "r" { "row" } else { "col" });
        }
        Frame::index(statement)
    };
    let spread = held(None, &[], through("C1", "up")).unwrap();
    let Some(FieldType::Index(ty)) = spread.field("x") else {
        panic!("x holds coordinates")
    };
    assert_eq!(ty.into, dimension(&dataset.cols, "col"));
    // Every row repeats the same coordinates.
    assert!(!ty.one_to_one && !ty.keeps_order);

    let sum = held(Some("sum".into()), &[], var("c1"));
    assert_eq!(
        sum.unwrap_err(),
        FrameError::CoordinatesCombined("x".into())
    );
    let reduced = held(None, &["r"], through("C1", "up"));
    assert_eq!(
        reduced.unwrap_err(),
        FrameError::NeedsAggregator("x".into())
    );
    let value = held(None, &[], through("C1", "s"));
    assert_eq!(
        value.unwrap_err(),
        FrameError::NotAnIndexField(FieldRef::new("C1", "s"))
    );
}

#[test]
fn every_variable_is_read_and_is_either_kept_or_reduced() {
    let dataset = stored();
    let mut unread = reduction(&dataset);
    let over = &mut unread.outputs[0].lines[0].over;
    let filtered = dimension(&cases(&dataset), "col");
    over.vars.push(("c1".into(), filtered));
    over.clauses.push(("c1".into(), Clause::Reduce));
    assert_eq!(rejected(unread), FrameError::VariableNotRead("c1".into()));

    let mut dropped = reduction(&dataset);
    dropped.outputs[0].lines[0].over.clauses.clear();
    assert_eq!(
        rejected(dropped),
        FrameError::VariableNotWritten("r".into())
    );

    let mut both = reduction(&dataset);
    both.outputs[0].lines[0]
        .over
        .clauses
        .push(("c".into(), Clause::Reduce));
    assert_eq!(
        rejected(both),
        FrameError::ReducedVariableWritten("c".into())
    );
}

#[test]
fn an_output_without_an_aggregator_gets_one_value_per_cell() {
    let dataset = stored();
    let mut reduced = reduction(&dataset);
    reduced.outputs[0].aggregator = None;
    assert_eq!(rejected(reduced), FrameError::NeedsAggregator("x".into()));

    let mut two = gather(&dataset);
    let line = two.outputs[0].lines[0].clone();
    two.outputs[0].lines.push(line);
    assert_eq!(
        rejected(two.clone()),
        FrameError::NeedsAggregator("x".into())
    );
    two.outputs[0].aggregator = Some("sum".into());
    assert!(Frame::index(two).is_ok());

    let mut masked = gather(&dataset);
    masked.outputs[0].lines[0].value =
        weighted([Expr::field("E", "DP")], Expr::field("C1", "is_case"));
    assert_eq!(rejected(masked), FrameError::NotOneValue("x".into()));

    // Writing through the index field of a filter reaches each cell once at most.
    let mut scatter = gather(&dataset);
    let to = &mut scatter.outputs[0].lines[0].over.to;
    to.insert("col".into(), through("C1", "up"));
    let scattered = Frame::index(scatter).unwrap();
    assert_eq!(scattered.roles()["col"], dimension(&dataset.cols, "col"));
}

#[test]
fn an_aggregator_has_to_take_the_arguments_and_the_weight() {
    let dataset = stored();
    let send = |term| {
        let mut statement = reduction(&dataset);
        statement.outputs[0].lines[0].value = term;
        Frame::index(statement)
    };
    let dp = || Expr::field("E", "DP");
    let called = Expr::apply("is_defined", [Expr::field("E", "GT")]);
    assert!(send(weighted([dp()], called)).is_ok());
    let calls = send(term([Expr::field("E", "GT")])).unwrap_err();
    assert_eq!(calls.to_string(), "no aggregator sum takes (call)");
    assert_eq!(
        send(weighted([dp()], dp())).unwrap_err(),
        FrameError::BadWeight(HailType::Int32)
    );
    // The state of a sum of integers is an integer.
    assert!(matches!(
        send(weighted([dp()], Expr::field("E", "y"))),
        Err(FrameError::Aggregator(_))
    ));
}

#[test]
fn lines_agree_on_what_they_write() {
    let dataset = stored();
    let mut types = reduction(&dataset);
    let mut other = types.outputs[0].lines[0].clone();
    other.value = term([Expr::field("E", "y")]);
    types.outputs[0].lines.push(other);
    assert_eq!(
        rejected(types),
        FrameError::LineTypesDiffer {
            output: "x".into(),
            first: vec![HailType::Int32],
            other: vec![HailType::Float64]
        }
    );

    // Whether they write one field or two.
    let mut other = reduction(&dataset).outputs.remove(0);
    other.lines[0].over.to = at([("row", var("r"))]);
    other.lines[0].over.clauses = vec![("c".into(), Clause::Reduce)];
    let mut one = reduction(&dataset);
    one.outputs[0].lines.extend(other.lines.clone());
    assert_eq!(rejected(one), FrameError::LineDimensionsDiffer);
    let mut two = reduction(&dataset);
    other.name = "x2".into();
    two.outputs.push(other);
    assert_eq!(rejected(two), FrameError::LineDimensionsDiffer);

    let mut none = reduction(&dataset);
    none.outputs[0].lines.clear();
    assert_eq!(rejected(none), FrameError::NoLine);
}

/// `n[r, c] <- count()` is 1 everywhere, so what it should have gone over was left out.
#[test]
fn a_count_of_one_thing_is_an_error() {
    let dataset = stored();
    let counted = |term, clause: bool| {
        let mut count = if clause {
            reduction(&dataset)
        } else {
            gather(&dataset)
        };
        count.outputs[0].aggregator = Some("count".into());
        count.outputs[0].lines[0].value = term;
        Frame::index(count)
    };
    assert!(counted(term([]), true).is_ok());
    let error = counted(term([]), false).unwrap_err();
    assert_eq!(error, FrameError::CountsOne("x".into()));
}

#[test]
fn names_are_used_once() {
    let dataset = stored();
    let mut inputs = gather(&dataset);
    inputs.outputs[0].lines[0].over.inputs[0].name = "C1".into();
    assert_eq!(rejected(inputs), FrameError::RepeatedName("C1".into()));

    let mut outputs = gather(&dataset);
    outputs.outputs.push(outputs.outputs[0].clone());
    assert_eq!(rejected(outputs), FrameError::RepeatedName("x".into()));

    let taken = dataset.cols.filter(&Expr::field("this", "is_case"), "s");
    assert_eq!(taken.unwrap_err(), FrameError::RepeatedName("s".into()));
}

#[test]
fn a_sort_is_by_fields_whose_values_have_an_order() {
    let dataset = stored();
    let error = |frame: &Frame, by: &str| frame.sort(&[by.into()], "up").unwrap_err();
    assert_eq!(
        error(&dataset.cols, "w"),
        FrameError::NotSortable("w".into(), HailType::Float64)
    );
    assert_eq!(
        error(&dataset.entries, "DP"),
        FrameError::NotOneDimension(2)
    );
    assert_eq!(
        error(&dataset.cols, "DP"),
        FrameError::Type(TypeError::UnknownField(FieldRef::new("this", "DP")))
    );
    let sorted = dataset.cols.sort(&["pop".into()], "up").unwrap();
    assert_eq!(
        error(&sorted, "up"),
        FrameError::IndexFieldAsValue(FieldRef::new("this", "up"))
    );
    let (_, dimension) = sorted.only_role().unwrap();
    let expected = DimensionKind::Discrete {
        key: Key::Fields(vec!["pop".into()]),
        ties: true,
    };
    assert_eq!(*dimension.kind(), expected);
}

#[test]
fn a_filter_takes_a_bool_over_one_dimension() {
    let dataset = stored();
    let error = |frame: &Frame, field| frame.filter(&Expr::field("this", field), "up").unwrap_err();
    assert_eq!(
        error(&dataset.cols, "pop"),
        FrameError::BadCondition(HailType::Str)
    );
    assert_eq!(
        error(&dataset.entries, "GT"),
        FrameError::NotOneDimension(2)
    );
    assert_eq!(
        error(&dataset.cols, "DP"),
        FrameError::Type(TypeError::UnknownField(FieldRef::new("this", "DP")))
    );
}

#[test]
fn every_call_of_a_constructor_makes_a_new_dimension() {
    let dataset = stored();
    let col = |frame: &Frame| dimension(frame, "col");
    let (first, second) = (cases(&dataset), cases(&dataset));
    assert_eq!(col(&first), col(&first.clone()));
    assert_ne!(col(&first), col(&second));
    assert_ne!(col(&first), col(&dataset.cols));

    // A statement makes none, so what is computed from one filtered frame lines up.
    let computed = |field| {
        Frame::index(statement(
            [("c1", col(&first))],
            vec![input("C1", &first, [("col", var("c1"))])],
            at([("col", var("c1"))]),
            [(field, None, term([Expr::field("C1", field)]))],
        ))
        .unwrap()
    };
    assert_eq!(col(&computed("s")), col(&computed("w")));
}

#[test]
fn a_stored_dimension_is_the_same_whenever_it_is_read() {
    let read = |path: &str, version: &str, name| {
        let source = SourceId {
            path: path.into(),
            version: version.into(),
        };
        let kind = DimensionKind::Discrete {
            key: Key::None,
            ties: false,
        };
        Dimension::read(&source, name, kind)
    };
    let row = read("a.mt", "1", "row");
    let again = read("a.mt", "1", "row");
    assert_eq!(row, again);
    assert_eq!(HashSet::from([row.clone(), again]).len(), 1);
    assert_ne!(row, read("a.mt", "1", "col"));
    assert_ne!(row, read("a.mt", "2", "row"));
    assert_ne!(row, read("b.mt", "1", "row"));
}

fn genome(contig: &str, length: i32) -> Dimension {
    let domain = Domain {
        contig: contig.into(),
        length,
    };
    Dimension::continuous("genome", domain)
}

#[test]
fn a_continuous_dimension_is_the_same_wherever_its_domain_is() {
    let chr1 = genome("chr1", 6);
    assert_eq!(HashSet::from([chr1.clone(), genome("chr1", 6)]).len(), 1);
    assert_ne!(chr1, genome("chr2", 6));
    assert_ne!(chr1, genome("chr1", 7));
    assert_ne!(chr1, dimension(&stored().rows, "row"));
}

/// Its fields are sampled at the coordinates of another dimension.
#[test]
fn a_continuous_dimension_is_read_through_an_index_field_only() {
    let (dataset, _, reference) = stored().with_variants(&mut Choices::new(vec![]));
    let points = Frame::points(&dimension(&reference, "genome")).unwrap();
    let located = dataset.rows.lookup(&["rid".into()], &points, "at").unwrap();
    // No two rows are at one locus here, since it is their whole key.
    assert_eq!(last_index(&located), [false, true, false, true]);
    let sample = |over: Dimension, frame, inner: Subscript| {
        let inputs = vec![
            input(
                "P",
                frame,
                [(if frame == &points { "genome" } else { "row" }, var("p"))],
            ),
            input("B", &reference, [("genome", inner), ("col", var("c"))]),
        ];
        let vars = [("p", over), ("c", dimension(&dataset.cols, "col"))];
        let to = at([("p", var("p")), ("c", var("c"))]);
        Frame::index(statement(
            vars,
            inputs,
            to,
            [("x", None, term([Expr::field("B", "DP")]))],
        ))
    };
    let row = dimension(&dataset.rows, "row");
    assert!(sample(row, &located, through("P", "at")).is_ok());

    let each_point = || FrameError::AtEachPoint("genome".into());
    let over = sample(dimension(&points, "genome"), &points, var("p"));
    assert_eq!(over.unwrap_err(), each_point());
    let locus = ["locus".into()];
    let yes = Expr::apply("is_defined", [Expr::field("this", "locus")]);
    assert_eq!(points.filter(&yes, "up").unwrap_err(), each_point());
    assert_eq!(points.sort(&locus, "up").unwrap_err(), each_point());
    assert_eq!(points.group(&locus, "to").unwrap_err(), each_point());
    let looked_up = points.lookup(&locus, &dataset.sites, "at");
    assert_eq!(looked_up.unwrap_err(), each_point());
    let by_text = dataset.rows.lookup(&["gene".into()], &points, "at");
    assert!(matches!(by_text, Err(FrameError::WrongKey { .. })));
}

/// The one frame of a program over the reference data of a dataset, or why it is wrong.
fn over_blocks(frame: &str) -> Result<(), String> {
    let (dataset, ..) = stored().with_variants(&mut Choices::new(vec![]));
    let (dataset, _) = dataset.with_intervals(&mut Choices::new(vec![]));
    let program = format!(
        "\
Genome [genome] {{locus}} = points(genome)
C [col] = read {{C}} {{w}}
V [row, col] = read {{V}} {{DP}}
B [genome, col] = read {{B}} {{MIN_DP, DP}}
{frame}
collect F
"
    );
    let names = ["mt@1.R", "mt@1.C", "mt@1.V", "mt@1.B", "exons@1.X"];
    let text = sparse::over(&dataset, &program, names);
    let action = Action::parse(&text, &dataset.stored());
    action.map(|_| ()).map_err(|error| error.to_string())
}

#[test]
fn what_contains_a_value_is_an_interval_of_its_type() {
    let of = |lookup: &str, line: &str| {
        over_blocks(&format!(
            "R [row] = read {{R}} {{rid, gene}}
X [exon] = read {{X}} {{start, end, name}}
{lookup}
F [exon] = {{ {line} }}"
        ))
    };
    let points = "G [genome] {+ x_of: ->? exon (ord)} = lookup(Genome.{locus} in X, contains)";
    let bases = "n[G.x_of[p]] <- sum(B.DP[p, c])";
    let good = [
        (points, format!("{bases}  weight bp(p)")),
        (
            "G [row] {+ x_of: ->? exon (ord)} = lookup(R.{rid} in X, contains)",
            "n[G.x_of[r]] <- sum(V.DP[r, c])".into(),
        ),
    ];
    for (lookup, line) in good {
        assert_eq!(of(lookup, &line), Ok(()), "{lookup}");
    }
    let needs = "genome is continuous, so what reduces it needs a measure of its stretches, as in `weight bp(p)`";
    let bad = [
        (points, bases, needs),
        (
            "G [genome] {+ x_of: ->? row} = lookup(Genome.{locus} in R, contains)",
            "n[x] = X.end[x]",
            "a key of two fields of its type, where it starts and ends, and not (int32) for (int32)",
        ),
        (
            "G [exon] {+ x_of: ->? exon} = lookup(X.{name} in X, contains)",
            "n[x] = X.end[x]",
            "a key of two fields of its type, where it starts and ends, and not (int32, int32) for (str)",
        ),
    ];
    for (lookup, line, error) in bad {
        let found = of(lookup, line).unwrap_err();
        assert!(found.ends_with(error), "{found}");
    }
}

#[test]
fn what_reduces_a_continuous_dimension_names_a_measure() {
    let good = [
        "F [col] = { n[c] <- count()  where B.DP[p, c] > 1  weight bp(p) }",
        "F [col] = { n[c] <- sum(B.DP[p, c] - B.MIN_DP[p, c])  weight bp(p) }",
        // Each point of the genome counts, whether or not something covers it.
        "F [col] = { n[c] <- count()  over p in B[p, c]  weight bp(p) }",
    ];
    for frame in good {
        assert_eq!(over_blocks(frame), Ok(()), "{frame}");
    }
    let needs = "genome is continuous, so what reduces it needs a measure";
    let bad = [
        ("F [col] = { n[c] <- count()  where B.DP[p, c] > 1 }", needs),
        (
            "F [col] = {\n  n[c] <- sum(B.DP[p, c])  weight bp(p)\n  m[c] <- sum(B.DP[p, c])\n}",
            needs,
        ),
        (
            "F [col] = { n[c] <- sum(V.DP[r, c])  weight bp(r) }",
            "only a variable that is reduced over a continuous dimension has a measure, and not r",
        ),
        (
            "F [col] = { n[c] <- sum(B.DP[p, c])  weight bp(c) }",
            "only a variable that is reduced over a continuous dimension has a measure, and not c",
        ),
        (
            "F [col] = { n[c] <- sum(B.DP[p, c])  weight bp(q) }",
            "no index variable is called q",
        ),
        (
            "F [col] = { n[c] <- sum(B.DP[p, c])  where Genome.locus[p] > 3  weight bp(p) }",
            "Genome.locus differs at each point of a stretch",
        ),
        (
            "F [col] = { n[c] <- mean(B.DP[p, c])  weight C.w[c]  weight bp(p) }",
            "n has a number and a measure as its weight",
        ),
        (
            "F [col] = { n[c] <- sum(B.DP[p, c])  weight bp(p)  weight bp(p) }",
            "a line has one measure",
        ),
        (
            "F [genome, col] = { n[p, c] = B.DP[p, c] + 1 }",
            "genome is continuous, and doing something at each of its points",
        ),
    ];
    for (frame, expected) in bad {
        let found = over_blocks(frame).unwrap_err();
        assert!(found.contains(expected), "{frame}\n{found}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn frames_are_listed_after_the_frames_they_are_made_from(
        action in generated(700, |c| {
            let dataset = dataset(c);
            action(c, &dataset)
        })
    ) {
        let frames = action.frames();
        for (i, frame) in frames.iter().enumerate() {
            prop_assert!(!frames[..i].contains(frame));
            for input in frame.inputs() {
                prop_assert!(frames[..i].contains(&input));
            }
        }
    }
}

#[test]
fn an_action_prints_in_the_notation_of_the_design() {
    let dataset = stored();
    let cases = cases(&dataset);
    let gathered = Frame::index(gather_at(&dataset, &cases)).unwrap();
    let zero = Expr::Literal(HailType::Int32, Value::Int32(0));
    let covered = Expr::apply(">", [Expr::field("X", "x"), zero]);
    let mean = Frame::index(statement(
        [
            ("r", dimension(&dataset.rows, "row")),
            ("c1", dimension(&cases, "col")),
        ],
        vec![input(
            "X",
            &gathered,
            [("row", var("r")), ("col", var("c1"))],
        )],
        at([("col", var("c1"))]),
        [(
            "dp",
            Some("mean"),
            weighted([Expr::field("X", "x")], covered),
        )],
    ))
    .unwrap();
    let expected = "\
dims:
  row : key(rid)
  col : unkeyed

E [row, col] = read mt@1.E {GT, DP, y}
C [col] = read mt@1.C {s, pop, is_case, w}
C1 [col1] {+ up: -> col (1:1, ord)} = filter(C, is_case)
F [row, col1] = { x[r, c1] = E.DP[r, C1.up[c1]] }
F1 [col1] = { dp[c1] <- mean(F.x[r, c1])  where F.x[r, c1] > 0 }
collect F1
";
    assert_eq!(Action::Collect(mean).to_string(), expected);
}

/// What is known of the index field that a frame has last.
fn last_index(frame: &Frame) -> [bool; 4] {
    match frame.fields().last() {
        Some((_, FieldType::Index(ty))) => [ty.never_na, ty.one_to_one, ty.onto, ty.keeps_order],
        _ => panic!("{frame} does not end in an index field"),
    }
}

#[test]
fn a_group_has_a_unique_key_that_its_members_point_to() {
    let dataset = stored();
    let by = ["gene".into()];
    let (groups, members) = dataset.rows.group(&by, "to").unwrap();
    assert_eq!(
        groups.unique_key().unwrap(),
        [("gene".into(), HailType::Str)]
    );
    assert_ne!(dimension(&groups, "row"), dimension(&dataset.rows, "row"));
    assert_eq!(dimension(&members, "row"), dimension(&dataset.rows, "row"));
    assert_eq!(last_index(&members), [true, false, true, false]);
    // By the key of the rows, no two are in one group and the order stays.
    let (_, members) = dataset.rows.group(&["rid".into()], "to").unwrap();
    assert_eq!(last_index(&members), [true, true, true, true]);

    assert_eq!(
        dataset.rows.group(&["AF".into()], "to").unwrap_err(),
        FrameError::NotSortable("AF".into(), HailType::Float64)
    );
    assert_eq!(
        dataset.entries.group(&["DP".into()], "to").unwrap_err(),
        FrameError::NotOneDimension(2)
    );
}

#[test]
fn a_lookup_needs_a_unique_key_that_the_frame_holds() {
    let dataset = stored();
    let (rows, cols, table) = (&dataset.rows, &dataset.cols, &dataset.table);
    let gene = ["gene".into()];
    let found = rows.lookup(&gene, table, "at").unwrap();
    assert_eq!(dimension(&found, "row"), dimension(rows, "row"));
    assert_eq!(last_index(&found), [false, false, false, false]);
    let rejected = |from: &Frame, at: &[Name], into| from.lookup(at, into, "at").unwrap_err();

    assert!(matches!(rejected(rows, &gene, cols), FrameError::NoKey(_)));
    let sorted = rows.sort(&gene, "up").unwrap();
    assert!(matches!(
        rejected(rows, &gene, &sorted),
        FrameError::RepeatedKey(_)
    ));
    let wrong = FrameError::WrongKey {
        key: vec![HailType::Str],
        found: vec![HailType::Int32],
    };
    assert_eq!(rejected(rows, &["rid".into()], table), wrong);

    // A field with the name of the key is not the key, unless it is a copy.
    let named = |field| {
        Frame::index(statement(
            [("r", dimension(rows, "row"))],
            vec![input("R", rows, [("row", var("r"))])],
            at([("row", var("r"))]),
            [("rid", None, term([field]))],
        ))
        .unwrap()
    };
    let rid = || Expr::field("R", "rid");
    assert!(named(rid()).unique_key().is_ok());
    let computed = named(Expr::apply("+", [rid(), rid()]));
    assert!(matches!(computed.unique_key(), Err(FrameError::NoKey(_))));
    let other = named(Expr::field("R", "AF"));
    assert!(matches!(other.unique_key(), Err(FrameError::NoKey(_))));
    // A filter keeps the key.
    let some = table.filter(
        &Expr::apply("is_defined", [Expr::field("this", "score")]),
        "up",
    );
    assert!(rows.lookup(&gene, &some.unwrap(), "at").is_ok());
}

/// Two grids can have the same blocks, and the places of each are a dimension of their own.
#[test]
fn a_grid_is_an_index_field_that_keeps_order() {
    let (dataset, calls, reference) = stored().with_variants(&mut Choices::new(vec![]));
    let strips = Dimension::blocks("strips");
    let of_rows = Grid::new(&calls, &"row".into(), &strips).unwrap();
    let of_genome = Grid::new(&reference, &"genome".into(), &strips).unwrap();
    for (grid, flat) in [
        (&of_rows, dimension(&dataset.rows, "row")),
        (&of_genome, dimension(&reference, "genome")),
    ] {
        assert_eq!([grid.flat(), grid.blocks()], [&flat, &strips]);
        assert_eq!(grid.numbers().only_role().unwrap().1, &strips);
        assert!(grid.numbers().field(NUMBER).is_some());
        assert_eq!(last_index(grid.block_of()), [true, false, false, true]);
        assert!(matches!(
            grid.block_of().kind(),
            FrameKind::BlockOf { index, .. } if **index == *BLOCK
        ));
    }
    let (rows, genome) = (&dataset.rows, dimension(&reference, "genome"));
    let two = FrameError::NotOneDimension(2);
    assert_eq!(calls.blocks(&strips, "b").unwrap_err(), two);
    let twice = rows.blocks(&strips, "AF").unwrap_err();
    assert_eq!(twice, FrameError::RepeatedName("AF".into()));
    assert!(matches!(
        Grid::new(rows, &"col".into(), &strips),
        Err(FrameError::UnknownRole { .. })
    ));
    assert!(matches!(
        Grid::new(&reference, &"col".into(), &strips),
        Err(FrameError::AtEachPoint(_))
    ));

    let places = |grid: &Grid| Dimension::places(grid.clone(), None);
    let of_row = places(&of_rows);
    assert_eq!(of_row, of_row.clone());
    assert_ne!(of_row, places(&of_rows));
    assert_eq!(of_row.flat(), of_rows.flat());
    assert!(of_row.domain().is_none() && strips.grid().is_none());
    // The places of the genome are its points, and still not the genome.
    let of_locus = places(&of_genome);
    assert_eq!(of_locus.domain(), genome.domain());
    assert_ne!(of_locus, genome);
    assert_ne!(of_locus, places(&of_genome));
    let source = |version: &str| SourceId {
        path: "vds".into(),
        version: version.into(),
    };
    let read = |version, grid: &Grid| {
        Dimension::places(grid.clone(), Some((&source(version), "loci in strips")))
    };
    assert_eq!(read("1", &of_genome), read("1", &of_genome));
    assert_ne!(read("1", &of_genome), read("2", &of_genome));
    let hashes: HashSet<Dimension> = [read("1", &of_genome), read("1", &of_genome), genome].into();
    assert_eq!(hashes.len(), 2);

    assert!(Dimension::counted("strips").is_counted() && !strips.is_counted());
}
