//! What a ragged dimension means: its lists against plain loops, and the laws of reading and reducing under a
//! parent.

use std::collections::BTreeMap;

use proptest::prelude::*;

use super::{evaluate, index, try_evaluate, values};
use crate::expr::Expr;
use crate::frames::{Body, Frame, Subscript};
use crate::model::{ModelError, ModelField, ModelFrame, OnError};
use crate::testing::frames::{
    Dataset, SHAPE, at, dataset, dimension, input, statement, term, through, value_fields, var,
    weighted,
};
use crate::testing::{Choices, exprs, generated};
use crate::types::{HailType, Name, Value, call};

/// The alleles of each row.
fn alleles(dataset: &Dataset) -> Frame {
    let mut stored = dataset.stored().into_iter();
    let frame = stored.find(|frame| frame.fields().any(|(name, _)| **name == *"AC"));
    frame.expect("it is there")
}

/// A dataset, an array for each entry, and a value for each allele of a row.
fn lists(choices: &mut Choices) -> (Dataset, Frame, Expr) {
    let dataset = dataset(choices).with_ragged(choices);
    let entries = &dataset.entries;
    let list = HailType::array(HailType::Float64);
    let list = exprs::expr(choices, &value_fields("E", entries), &list, SHAPE);
    let lists = index(statement(
        [
            ("r", dimension(entries, "row")),
            ("c", dimension(entries, "col")),
        ],
        vec![input("E", entries, [("row", var("r")), ("col", var("c"))])],
        at([("row", var("r")), ("col", var("c"))]),
        [("list", None, term([list]))],
    ));
    let alleles = alleles(&dataset);
    let value = exprs::expr(
        choices,
        &value_fields("A", &alleles),
        &HailType::Int32,
        SHAPE,
    );
    (dataset, lists, value)
}

/// A reduction of the alleles of the row at `row`, for each `r` of a frame, into the cells at `to`.
fn reduced(rows: &Frame, alleles: &Frame, value: &Expr, row: Subscript, to: Subscript) -> Frame {
    index(statement(
        [
            ("r", dimension(rows, "row")),
            ("a", dimension(alleles, "allele")),
        ],
        vec![
            input("R", rows, [("row", var("r"))]),
            input("A", alleles, [("row", row), ("allele", var("a"))]),
        ],
        at([("row", to)]),
        [
            ("sum", Some("sum"), term([value.clone()])),
            ("first", Some("first"), term([value.clone()])),
            ("count", Some("count"), term([])),
        ],
    ))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    /// The elements are in the order of the arrays, and a reduction under a parent is one of its array.
    #[test]
    fn elements_are_what_a_loop_over_the_arrays_gives(
        (dataset, lists, _) in generated(400, lists)
    ) {
        let arrays = values(&evaluate(&dataset, &lists), "list");
        let array = |value: &Value| match value {
            Value::Array(array) => array.clone(),
            _ => vec![],
        };
        let elements = lists.elements("list", "elem").unwrap();
        let found = evaluate(&dataset, &elements);
        let all: Vec<Value> = arrays.iter().flat_map(array).collect();
        // `NaN` is not equal to itself in a value, but is printed the same.
        prop_assert_eq!(format!("{:?}", values(&found, "elem")), format!("{all:?}"));
        let positions = arrays.iter().flat_map(|value| 0..array(value).len());
        let positions = positions.map(|i| Value::Int32(i32::try_from(i).unwrap()));
        prop_assert_eq!(values(&found, "pos"), positions.collect::<Vec<_>>());
        prop_assert_eq!(found.cells(), all.len());

        let per_entry = index(statement(
            [
                ("r", dimension(&elements, "row")),
                ("c", dimension(&elements, "col")),
                ("e", dimension(&elements, "elem")),
            ],
            vec![input(
                "L",
                &elements,
                [("row", var("r")), ("col", var("c")), ("elem", var("e"))],
            )],
            at([("row", var("r")), ("col", var("c"))]),
            [
                ("count", Some("count"), term([])),
                ("last", Some("sum"), weighted(
                    [Expr::field("L", "pos")],
                    Expr::apply("is_defined", [Expr::field("L", "elem")]),
                )),
            ],
        ));
        let found = evaluate(&dataset, &per_entry);
        let counts = arrays.iter().map(|value| Value::Int64(array(value).len() as i64));
        prop_assert_eq!(values(&found, "count"), counts.collect::<Vec<_>>());
        let sums = arrays.iter().map(|value| {
            let array = array(value);
            let defined = (0i64..).zip(&array).filter(|(_, value)| !value.is_na());
            Value::Int64(defined.map(|(i, _)| i).sum())
        });
        prop_assert_eq!(values(&found, "last"), sums.collect::<Vec<_>>());
    }

    /// Reading through an index field commutes with a reduction under the parent, whether what is reduced is
    /// kept on the filtered rows first or not.
    #[test]
    fn a_reduction_can_be_read_through_the_parent(
        (dataset, value, keep) in generated(500, |c| {
            let (dataset, _, value) = lists(c);
            let keep = exprs::expr(c, &value_fields("this", &dataset.rows), &HailType::Bool, SHAPE);
            (dataset, value, keep)
        })
    ) {
        let alleles = alleles(&dataset);
        let rows = &dataset.rows;
        let kept = rows.filter(&keep, "up").unwrap();
        let whole = reduced(rows, &alleles, &value, var("r"), var("r"));
        let names = ["sum", "first", "count"];
        let after = index(statement(
            [("r1", dimension(&kept, "row"))],
            vec![
                input("K", &kept, [("row", var("r1"))]),
                input("S", &whole, [("row", through("K", "up"))]),
            ],
            at([("row", var("r1"))]),
            names.map(|name| (name, None, term([Expr::field("S", name)]))),
        ));
        let direct = reduced(&kept, &alleles, &value, through("R", "up"), var("r"));

        let gathered = index(statement(
            [("r1", dimension(&kept, "row")), ("a", dimension(&alleles, "allele"))],
            vec![
                input("K", &kept, [("row", var("r1"))]),
                input("A", &alleles, [("row", through("K", "up")), ("allele", var("a"))]),
            ],
            at([("row", var("r1")), ("allele", var("a"))]),
            [
                ("value", None, term([value.clone()])),
                ("old", None, Body::Index(var("a"))),
            ],
        ));
        let through_old = index(statement(
            [("r1", dimension(&kept, "row")), ("a", dimension(&alleles, "allele"))],
            vec![
                input("K", &kept, [("row", var("r1"))]),
                input("G", &gathered, [("row", var("r1")), ("allele", var("a"))]),
                input("A", &alleles, [("row", through("K", "up")), ("allele", through("G", "old"))]),
            ],
            at([("row", var("r1"))]),
            [
                ("sum", Some("sum"), term([Expr::field("G", "value")])),
                ("first", Some("first"), term([value])),
                ("count", Some("count"), term([])),
            ],
        ));
        let expected = evaluate(&dataset, &after);
        prop_assert_eq!(&evaluate(&dataset, &direct), &expected);
        prop_assert_eq!(&evaluate(&dataset, &through_old), &expected);
    }

    /// A filter's index field turned around is `NA` where a row was dropped, and nothing is under that.
    #[test]
    fn a_parent_that_is_na_has_no_children(
        (dataset, value, keep) in generated(500, |c| {
            let (dataset, _, value) = lists(c);
            let keep = exprs::expr(c, &value_fields("this", &dataset.rows), &HailType::Bool, SHAPE);
            (dataset, value, keep)
        })
    ) {
        let alleles = alleles(&dataset);
        let rows = &dataset.rows;
        let kept = rows.filter(&keep, "up").unwrap();
        let down = index(statement(
            [("r1", dimension(&kept, "row"))],
            vec![input("K", &kept, [("row", var("r1"))])],
            at([("row", through("K", "up"))]),
            [("down", None, Body::Index(var("r1")))],
        ));
        let around = index(statement(
            [("r", dimension(rows, "row"))],
            vec![
                input("D", &down, [("row", var("r"))]),
                input("K", &kept, [("row", through("D", "down"))]),
            ],
            at([("row", var("r"))]),
            [("same", None, Body::Index(through("K", "up")))],
        ));
        let ModelField::Index(places) = &evaluate(&dataset, &around).fields["same"] else {
            panic!("it is an index field")
        };
        let whole = evaluate(&dataset, &reduced(rows, &alleles, &value, var("r"), var("r")));
        let there = reduced(&around, &alleles, &value, through("R", "same"), var("r"));
        let there = evaluate(&dataset, &there);
        for (name, empty) in [("sum", Value::Int64(0)), ("first", Value::NA), ("count", Value::Int64(0))] {
            let whole = values(&whole, name).into_iter().zip(places);
            let expected = whole.map(|(value, place)| place.map_or(empty.clone(), |_| value));
            prop_assert_eq!(values(&there, name), expected.collect::<Vec<_>>());
        }
    }

    /// All the alleles of the rows that go to one place are reduced there, which can be done row by row first.
    #[test]
    fn a_reduction_over_a_parent_and_its_child_has_two_phases(
        (dataset, value) in generated(500, |c| {
            let (dataset, _, value) = lists(c);
            (dataset, value)
        })
    ) {
        let alleles = alleles(&dataset);
        // Some rows find nothing, and go nowhere.
        let found = dataset.rows.lookup(&["gene".into()], &dataset.table, "at").unwrap();
        let at_once = reduced(&found, &alleles, &value, var("r"), through("R", "at"));
        let each = reduced(&found, &alleles, &value, var("r"), var("r"));
        let after = index(statement(
            [("r", dimension(&found, "row"))],
            vec![
                input("R", &found, [("row", var("r"))]),
                input("S", &each, [("row", var("r"))]),
            ],
            at([("row", through("R", "at"))]),
            [
                ("sum", Some("sum"), term([Expr::field("S", "sum")])),
                ("count", Some("sum"), term([Expr::field("S", "count")])),
            ],
        ));
        let (at_once, after) = (evaluate(&dataset, &at_once), evaluate(&dataset, &after));
        for name in ["sum", "count"] {
            prop_assert_eq!(values(&at_once, name), values(&after, name));
        }
    }
}

/// The calls of a dataset, and the alleles that they hold.
fn calls(dataset: &Dataset) -> (Frame, Frame) {
    let mut stored = dataset.stored().into_iter();
    let calls = stored.find(|frame| frame.field("num").is_some());
    (calls.expect("they are there"), alleles(dataset))
}

/// The numbers in the calls of a field, for each cell.
fn numbers(frame: &ModelFrame, field: &str) -> Vec<Vec<usize>> {
    let numbers = |value: Value| match value {
        Value::Call(call) => {
            let (numbers, _) = call::unpack(call).expect("a packed call");
            numbers.into_iter().map(|number| number as usize).collect()
        }
        _ => vec![],
    };
    values(frame, field).into_iter().map(numbers).collect()
}

/// How often each allele of a row is in the copies of its calls.
fn allele_counts(copies: &Frame) -> Frame {
    index(statement(
        ["row", "col", "copy"].map(|role| (role, dimension(copies, role))),
        vec![input(
            "C",
            copies,
            ["row", "col", "copy"].map(|role| (role, var(role))),
        )],
        at([("row", var("row")), ("allele", through("C", "elem"))]),
        [("ac", Some("count"), term([]))],
    ))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    /// The copies of the calls point where their numbers count to, whether the dataset says so or a lookup
    /// does. Counting them gives what the aggregator of whole calls gives.
    #[test]
    fn copies_are_the_numbers_in_the_calls(
        dataset in generated(400, |c| dataset(c).with_ragged(c)), looks_up in any::<bool>()
    ) {
        let (calls, alleles) = calls(&dataset);
        let looked_up = calls.lookup_number(&"num".into(), &alleles, "to").unwrap();
        let field = if looks_up { "to" } else { "GT" };
        let copies = looked_up.elements(field, "copy").unwrap();
        let expected = numbers(&evaluate(&dataset, &looked_up), field);
        let found = evaluate(&dataset, &copies);
        let ModelField::Index(places) = &found.fields["elem"] else {
            panic!("it is an index field")
        };
        let all: Vec<_> = expected.concat().into_iter().map(Some).collect();
        prop_assert_eq!(places, &all);

        let whole = index(statement(
            [("r", dimension(&calls, "row")), ("c", dimension(&calls, "col"))],
            vec![input("G", &looked_up, [("row", var("r")), ("col", var("c"))])],
            at([("row", var("r"))]),
            [("ac", Some("allele_counts"), term([Expr::field("G", field)]))],
        ));
        let whole = values(&evaluate(&dataset, &whole), "ac");
        let counted = evaluate(&dataset, &allele_counts(&copies));
        let starts = &counted.ragged[0].1;
        let counts = values(&counted, "ac");
        for (row, whole) in whole.into_iter().enumerate() {
            let Value::Array(whole) = whole else { panic!("it has counts") };
            // It has as many as the largest number, and there may be more alleles.
            let mut here = counts[starts[row]..starts[row + 1]].to_vec();
            prop_assert!(here.len() >= whole.len());
            prop_assert!(here.split_off(whole.len()).iter().all(|count| *count == Value::Int64(0)));
            prop_assert_eq!(here, whole);
        }
    }

    /// The copies can be taken before the rows are filtered, or after.
    #[test]
    fn a_filter_and_the_copies_of_a_call_commute(
        (dataset, keep) in generated(500, |c| {
            let dataset = dataset(c).with_ragged(c);
            let keep = exprs::expr(c, &value_fields("this", &dataset.rows), &HailType::Bool, SHAPE);
            (dataset, keep)
        })
    ) {
        let (calls, alleles) = calls(&dataset);
        let kept = dataset.rows.filter(&keep, "up").unwrap();
        let moved = index(statement(
            [("r1", dimension(&kept, "row")), ("c", dimension(&calls, "col"))],
            vec![
                input("K", &kept, [("row", var("r1"))]),
                input("G", &calls, [("row", through("K", "up")), ("col", var("c"))]),
            ],
            at([("row", var("r1")), ("col", var("c"))]),
            [("GT", None, term([Expr::field("G", "GT")]))],
        ));
        let sum = |copies: &Frame, row: Subscript| {
            let sum = index(statement(
                [
                    ("r1", dimension(&kept, "row")),
                    ("c", dimension(copies, "col")),
                    ("i", dimension(copies, "copy")),
                ],
                vec![
                    input("K", &kept, [("row", var("r1"))]),
                    input("C", copies, [("row", row), ("col", var("c")), ("copy", var("i"))]),
                    input("A", &alleles, [
                        ("row", through("K", "up")),
                        ("allele", through("C", "elem")),
                    ]),
                ],
                at([("row", var("r1")), ("col", var("c"))]),
                [
                    ("sum", Some("sum"), term([Expr::field("A", "AC")])),
                    ("count", Some("count"), term([])),
                ],
            ));
            evaluate(&dataset, &sum)
        };
        let before = sum(&calls.elements("GT", "copy").unwrap(), through("K", "up"));
        let after = sum(&moved.elements("GT", "copy").unwrap(), var("r1"));
        prop_assert_eq!(before, after);
    }
}

/// A number with no allele is an error where a call is said to hold alleles: in a lookup, in a stored frame,
/// and for a literal that is one of the values of a field.
#[test]
fn a_call_with_an_allele_that_there_is_not_is_an_error() {
    let dataset = dataset(&mut Choices::new((2..200).collect()));
    // Two alleles in each row.
    let dataset = dataset.with_ragged(&mut Choices::new(vec![2; 400]));
    let (calls, alleles) = calls(&dataset);
    let looked_up = calls.lookup_number(&"num".into(), &alleles, "to").unwrap();
    let evaluate = |frame: &Frame, field: &str, call: &[u32]| {
        let read = |source: &_, name: &Name| {
            let mut frame = dataset.read(source, name);
            if let Some(ModelField::Values(calls)) = frame.fields.get_mut(field) {
                calls[0] = Value::Call(call::pack(call, false).unwrap());
            }
            frame
        };
        let action = crate::frames::Action::Collect(frame.clone());
        crate::model::eval(&action, &read, OnError::Raise)
    };
    for call in [&[][..], &[1], &[0, 1]] {
        assert!(evaluate(&looked_up, "num", call).is_ok());
        assert!(evaluate(&calls, "GT", call).is_ok());
    }
    let expected = "to has call(0, 2), and there are 2 of allele";
    let error = evaluate(&looked_up, "num", &[0, 2]).unwrap_err();
    assert_eq!(error.to_string(), expected);
    let ModelError::BadSource { problem, .. } = evaluate(&calls, "GT", &[2]).unwrap_err() else {
        panic!("another error")
    };
    assert_eq!(problem, "GT has call(2), and there are 2 of allele");

    let filled = |call: &[u32]| {
        let call = Value::Call(call::pack(call, false).unwrap());
        let call = Expr::Literal(HailType::Call, call);
        let is_known = Expr::apply("is_defined", [Expr::field("G", "GT")]);
        let filled = Expr::if_else(is_known, call, Expr::field("G", "GT"));
        index(statement(
            [
                ("r", dimension(&calls, "row")),
                ("c", dimension(&calls, "col")),
            ],
            vec![input("G", &calls, [("row", var("r")), ("col", var("c"))])],
            at([("row", var("r")), ("col", var("c"))]),
            [("GT", None, term([filled]))],
        ))
    };
    assert!(evaluate(&filled(&[0, 0]), "GT", &[0]).is_ok());
    let error = evaluate(&filled(&[2, 2]), "GT", &[0]).unwrap_err();
    assert!(matches!(error, ModelError::NoCoordinate { extent: 2, .. }));
}

/// The lists of two frames over one dimension are the same, and are known under every parent.
#[test]
fn lists_that_do_not_fit_are_an_error() {
    let dataset = dataset(&mut Choices::new((2..200).collect()));
    let dataset = dataset.with_ragged(&mut Choices::new(vec![2; 40]));
    let alleles = alleles(&dataset);
    assert!(try_evaluate(&dataset, &alleles, OnError::Raise).is_ok());
    let evaluate = |change: &dyn Fn(&mut Vec<usize>)| {
        let read = |source: &_, name: &Name| {
            let mut frame = dataset.read(source, name);
            change(&mut frame.ragged[0].1);
            frame
        };
        let action = crate::frames::Action::Collect(alleles.clone());
        match crate::model::eval(&action, &read, OnError::Raise) {
            Err(ModelError::BadSource { problem, .. }) => problem,
            other => panic!("{other:?}"),
        }
    };
    let rows = dataset.extent("row");
    assert!(rows > 1);
    let lists = format!("allele does not have {rows} lists");
    assert_eq!(evaluate(&|starts| starts.truncate(rows)), lists);
    assert_eq!(evaluate(&|starts| starts[0] = 1), lists);
    let cells = |starts: &mut Vec<usize>| starts[rows] += 1;
    assert!(evaluate(&cells).starts_with("AC is not "));
}

/// The cells are in the order of the header, where what a parent is comes first.
#[test]
fn a_ragged_role_comes_after_the_others() {
    let dataset = dataset(&mut Choices::new((2..200).collect()));
    let dataset = dataset.with_ragged(&mut Choices::new(vec![2; 40]));
    let frame = evaluate(&dataset, &alleles(&dataset));
    let rows = dataset.extent("row");
    assert_eq!(frame.extents, BTreeMap::from([("row".into(), rows)]));
    let starts: Vec<usize> = (0..=rows).map(|row| row * 2).collect();
    assert_eq!(frame.ragged, [("allele".into(), starts)]);
    let ModelField::Values(counts) = &frame.fields["AC"] else {
        panic!("it has values")
    };
    assert_eq!(counts.len(), rows * 2);
}
