//! Hand-written cases for each form, the laws a statement and a Filter obey, and the tracer's
//! pipeline against plain loops.

mod ragged;

use std::collections::{BTreeMap, HashMap};

use proptest::prelude::*;

use crate::expr::Expr;
use crate::frames::{
    Action, BLOCK, Body, Dimension, FieldType, Frame, FrameError, FrameKind, Grid, Line, Output,
    SourceId, Statement,
};
use crate::model::{ModelError, ModelField, ModelFrame, OnError, eval, eval_in_blocks};
use crate::testing::frames::{
    Dataset, action, at, dataset, dimension, input, statement, term, through, untyped, var,
    weighted,
};
use crate::testing::ragged::action as ragged_action;
use crate::testing::{Choices, generated};
use crate::types::{HailType, Name, Value};

fn index(statement: Statement<Expr>) -> Frame {
    Frame::index(statement).unwrap()
}

fn evaluate(dataset: &Dataset, frame: &Frame) -> ModelFrame {
    try_evaluate(dataset, frame, OnError::Raise).unwrap()
}

fn try_evaluate(
    dataset: &Dataset,
    frame: &Frame,
    on_error: OnError,
) -> Result<ModelFrame, ModelError> {
    let action = Action::Collect(frame.clone());
    eval(
        &action,
        &|source, name| dataset.read(source, name),
        on_error,
    )
}

fn values(frame: &ModelFrame, field: &str) -> Vec<Value> {
    match &frame.fields[field] {
        ModelField::Values(values) => values.clone(),
        ModelField::Index(_) => panic!("{field} is an index field"),
    }
}

fn float(x: f64) -> Expr {
    Expr::Literal(HailType::Float64, Value::Float64(x))
}

fn string(x: &str) -> Expr {
    Expr::Literal(HailType::Str, Value::Str(x.into()))
}

fn defined(expr: Expr) -> Expr {
    Expr::apply("is_defined", [expr])
}

/// The pipeline the tracer starts from:
///
/// ```python
/// mt = mt.filter_cols(mt.pop == 'EUR')
/// mt = mt.filter_rows(mt.AF > 0.5)
/// mt = mt.annotate_rows(cr = hl.agg.fraction(hl.is_defined(mt.GT)))
/// mt = mt.filter_rows(mt.cr > 0.6)
/// mt = mt.annotate_cols(dp = hl.agg.mean(mt.DP))
/// ```
///
/// Returns the frames behind `mt.rows()` and `mt.cols()`.
fn tracer(dataset: &Dataset) -> (Frame, Frame) {
    let c1 = dataset
        .cols
        .filter(
            &Expr::apply("==", [Expr::field("this", "pop"), string("EUR")]),
            "up_c",
        )
        .unwrap();
    let col = || dimension(&c1, "col");
    let e1 = index(statement(
        [("r", dimension(&dataset.rows, "row")), ("c1", col())],
        vec![
            input(
                "E",
                &dataset.entries,
                [("row", var("r")), ("col", through("C1", "up_c"))],
            ),
            input("C1", &c1, [("col", var("c1"))]),
        ],
        at([("row", var("r")), ("col", var("c1"))]),
        [
            ("GT", None, term([Expr::field("E", "GT")])),
            ("DP", None, term([Expr::field("E", "DP")])),
        ],
    ));
    let filter_rows = |rows: &Frame, entries: &Frame, keep: Expr, up: &'static str| {
        let kept = rows.filter(&keep, up).unwrap();
        let moved = index(statement(
            [("r1", dimension(&kept, "row")), ("c1", col())],
            vec![
                input(
                    "E",
                    entries,
                    [("row", through("R1", up)), ("col", var("c1"))],
                ),
                input("R1", &kept, [("row", var("r1"))]),
            ],
            at([("row", var("r1")), ("col", var("c1"))]),
            [
                ("GT", None, term([Expr::field("E", "GT")])),
                ("DP", None, term([Expr::field("E", "DP")])),
            ],
        ));
        (kept, moved)
    };
    let common = Expr::apply(">", [Expr::field("this", "AF"), float(0.5)]);
    let (r1, e2) = filter_rows(&dataset.rows, &e1, common, "up_r");

    // A fraction is two counts and a map.
    let row1 = || dimension(&r1, "row");
    let counts = index(statement(
        [("r1", row1()), ("c1", col())],
        vec![input("E2", &e2, [("row", var("r1")), ("col", var("c1"))])],
        at([("row", var("r1"))]),
        [
            ("n", Some("count"), term([])),
            (
                "called",
                Some("count"),
                weighted([], defined(Expr::field("E2", "GT"))),
            ),
        ],
    ));
    let n_is_0 = Expr::apply(
        "==",
        [
            Expr::field("N", "n"),
            Expr::Literal(HailType::Int64, Value::Int64(0)),
        ],
    );
    let fraction = Expr::if_else(
        n_is_0,
        Expr::Literal(HailType::Float64, Value::NA),
        Expr::apply("/", [Expr::field("N", "called"), Expr::field("N", "n")]),
    );
    let with_cr = index(statement(
        [("r1", row1())],
        vec![
            input("R1", &r1, [("row", var("r1"))]),
            input("N", &counts, [("row", var("r1"))]),
        ],
        at([("row", var("r1"))]),
        [
            ("rid", None, term([Expr::field("R1", "rid")])),
            ("cr", None, term([fraction])),
        ],
    ));
    let called = Expr::apply(">", [Expr::field("this", "cr"), float(0.6)]);
    let (r2, e3) = filter_rows(&with_cr, &e2, called, "up_r1");

    let dp = index(statement(
        [("r2", dimension(&r2, "row")), ("c1", col())],
        vec![input("E3", &e3, [("row", var("r2")), ("col", var("c1"))])],
        at([("col", var("c1"))]),
        [("dp", Some("mean"), term([Expr::field("E3", "DP")]))],
    ));
    let cols = index(statement(
        [("c1", col())],
        vec![
            input("C1", &c1, [("col", var("c1"))]),
            input("D", &dp, [("col", var("c1"))]),
        ],
        at([("col", var("c1"))]),
        [
            ("s", None, term([Expr::field("C1", "s")])),
            ("dp", None, term([Expr::field("D", "dp")])),
        ],
    ));
    (r2, cols)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn the_tracer_pipeline_equals_plain_loops(dataset in generated(250, dataset)) {
        let stored = |frame: &Frame, field: &str| values(&evaluate(&dataset, frame), field);
        let (rid, af) = (stored(&dataset.rows, "rid"), stored(&dataset.rows, "AF"));
        let (s, pop) = (stored(&dataset.cols, "s"), stored(&dataset.cols, "pop"));
        let (gt, dp) = (stored(&dataset.entries, "GT"), stored(&dataset.entries, "DP"));
        // Cells are in the order of the role names, so the row varies fastest.
        let cell = |r: usize, c: usize| c * rid.len() + r;

        let cols: Vec<usize> =
            (0..s.len()).filter(|&c| pop[c] == Value::Str("EUR".into())).collect();
        let (mut rows, mut call_rates) = (Vec::new(), Vec::new());
        for r in 0..rid.len() {
            if !matches!(af[r], Value::Float64(af) if af > 0.5) || cols.is_empty() {
                continue;
            }
            let called = cols.iter().filter(|&&c| !gt[cell(r, c)].is_na()).count();
            let rate = f64::from(u32::try_from(called).unwrap())
                / f64::from(u32::try_from(cols.len()).unwrap());
            if rate > 0.6 {
                rows.push(r);
                call_rates.push(Value::Float64(rate));
            }
        }
        let mean_dp = cols.iter().map(|&c| {
            let depths: Vec<f64> = rows
                .iter()
                .filter_map(|&r| match dp[cell(r, c)] {
                    Value::Int32(dp) => Some(f64::from(dp)),
                    _ => None,
                })
                .collect();
            Value::Float64(depths.iter().sum::<f64>() / f64::from(u32::try_from(depths.len()).unwrap()))
        });

        let (kept, columns) = tracer(&dataset);
        let (kept, columns) = (evaluate(&dataset, &kept), evaluate(&dataset, &columns));
        prop_assert_eq!(values(&kept, "cr"), call_rates);
        let expected: Vec<Value> = rows.iter().map(|&r| rid[r].clone()).collect();
        prop_assert_eq!(values(&kept, "rid"), expected);
        let expected: Vec<Value> = cols.iter().map(|&c| s[c].clone()).collect();
        prop_assert_eq!(values(&columns, "s"), expected);
        prop_assert_eq!(values(&columns, "dp"), mean_dp.collect::<Vec<_>>());
    }

    #[test]
    fn a_filter_is_a_weight(dataset in generated(250, dataset)) {
        let entries = [("row", var("r")), ("col", var("c"))];
        let is_case = |input| Expr::field(input, "is_case");
        let y = || [Expr::field("E", "y")];
        let row = || dimension(&dataset.rows, "row");
        let all = index(statement(
            [("r", row()), ("c", dimension(&dataset.cols, "col"))],
            vec![
                input("E", &dataset.entries, entries),
                input("C", &dataset.cols, [("col", var("c"))]),
            ],
            at([("row", var("r"))]),
            [("x", Some("sum"), weighted(y(), is_case("C")))],
        ));
        let cases = dataset.cols.filter(&is_case("this"), "up").unwrap();
        let filtered = index(statement(
            [("r", row()), ("c1", dimension(&cases, "col"))],
            vec![
                input("E", &dataset.entries, [("row", var("r")), ("col", through("C1", "up"))]),
                input("C1", &cases, [("col", var("c1"))]),
            ],
            at([("row", var("r"))]),
            [("x", Some("sum"), term(y()))],
        ));
        prop_assert_eq!(evaluate(&dataset, &all), evaluate(&dataset, &filtered));
    }

    #[test]
    fn reducing_one_variable_after_another_equals_reducing_both(
        dataset in generated(250, dataset)
    ) {
        let vars = || [
            ("r", dimension(&dataset.rows, "row")),
            ("c", dimension(&dataset.cols, "col")),
        ];
        let entries = || vec![
            input("E", &dataset.entries, [("row", var("r")), ("col", var("c"))]),
        ];
        let sum = |input, field| [("x", Some("sum"), term([Expr::field(input, field)]))];
        let both = index(statement(vars(), entries(), at([]), sum("E", "y")));
        let by_row = index(statement(vars(), entries(), at([("row", var("r"))]), sum("E", "y")));
        let [row, _] = vars();
        let then = index(statement(
            [row],
            vec![input("S", &by_row, [("row", var("r"))])],
            at([]),
            sum("S", "x"),
        ));
        prop_assert_eq!(evaluate(&dataset, &both), evaluate(&dataset, &then));
    }

    #[test]
    fn a_scatter_undoes_a_gather_where_it_reaches(dataset in generated(250, dataset)) {
        let cases = dataset.cols.filter(&Expr::field("this", "is_case"), "up").unwrap();
        let there = index(statement(
            [("c1", dimension(&cases, "col"))],
            vec![input("C1", &cases, [("col", var("c1"))])],
            at([("col", through("C1", "up"))]),
            [("w", None, term([Expr::field("C1", "w")]))],
        ));
        let back = evaluate(&dataset, &there);
        let cols = evaluate(&dataset, &dataset.cols);
        let is_case = values(&cols, "is_case");
        let expected: Vec<Value> = values(&cols, "w")
            .into_iter()
            .zip(is_case)
            .map(|(w, case)| if case == Value::Bool(true) { w } else { Value::NA })
            .collect();
        prop_assert_eq!(values(&back, "w"), expected);
    }

    #[test]
    fn reading_through_a_composed_index_field_equals_reading_through_each(
        dataset in generated(250, dataset)
    ) {
        let cols = &dataset.cols;
        let c1 = cols.filter(&Expr::field("this", "is_case"), "up").unwrap();
        let heavy = Expr::apply(">", [Expr::field("this", "w"), float(0.25)]);
        let c2 = c1.filter(&heavy, "up2").unwrap();
        let composed = index(statement(
            [("c2", dimension(&c2, "col"))],
            vec![
                input("C2", &c2, [("col", var("c2"))]),
                input("C1", &c1, [("col", through("C2", "up2"))]),
            ],
            at([("col", var("c2"))]),
            [("up", None, Body::Index(through("C1", "up")))],
        ));
        // The filter carried the same field along by itself.
        let carried = evaluate(&dataset, &c2);
        prop_assert_eq!(&evaluate(&dataset, &composed).fields["up"], &carried.fields["up"]);
        prop_assert_eq!(composed.field("up"), c2.field("up"));
    }

    /// A body that gives a value for `NA` gives one where the index is `NA`, unless that is tested.
    #[test]
    fn a_strict_body_moves_through_an_index_field_that_may_be_na(
        dataset in generated(250, dataset)
    ) {
        let found = dataset.rows.lookup(&["gene".into()], &dataset.table, "at").unwrap();
        let strict = |input: &str| Expr::apply("*", [Expr::field(input, "score"), float(2.0)]);
        let filled = |input: &str| Expr::apply("coalesce", [Expr::field(input, "score"), float(0.0)]);
        let there = index(statement(
            [("t", dimension(&dataset.table, "row"))],
            vec![input("T", &dataset.table, [("row", var("t"))])],
            at([("row", var("t"))]),
            [("strict", None, term([strict("T")])), ("filled", None, term([filled("T")]))],
        ));
        let read = evaluate(&dataset, &index(statement(
            [("r", dimension(&dataset.rows, "row"))],
            vec![
                input("F", &found, [("row", var("r"))]),
                input("T", &dataset.table, [("row", through("F", "at"))]),
                input("B", &there, [("row", through("F", "at"))]),
            ],
            at([("row", var("r"))]),
            [
                ("strict", None, term([Expr::field("B", "strict")])),
                ("strict_moved", None, term([strict("T")])),
                ("filled", None, term([Expr::field("B", "filled")])),
                ("filled_moved", None, term([filled("T")])),
            ],
        )));
        prop_assert_eq!(values(&read, "strict"), values(&read, "strict_moved"));
        let ModelField::Index(places) = &evaluate(&dataset, &found).fields["at"] else {
            panic!("a Lookup makes an index field")
        };
        let moved = values(&read, "filled_moved").into_iter().zip(places);
        let guarded: Vec<Value> =
            moved.map(|(value, place)| place.map_or(Value::NA, |_| value)).collect();
        prop_assert_eq!(values(&read, "filled"), guarded);
    }

    #[test]
    fn pushes_compose_where_either_index_field_may_be_na(dataset in generated(250, dataset)) {
        let (rows, table) = (&dataset.rows, &dataset.table);
        let (pops, _) = dataset.cols.group(&["pop".into()], "to").unwrap();
        let first = rows.lookup(&["gene".into()], table, "at").unwrap();
        let second = table.lookup(&["name".into()], &pops, "at").unwrap();
        let sums = |input: &str, fields: [&str; 2]| {
            let [n, x] = fields.map(|field| term([Expr::field(input, field)]));
            [("n", Some("sum"), n), ("x", Some("sum"), x)]
        };
        let to_table = index(statement(
            [("r", dimension(rows, "row"))],
            vec![input("F", &first, [("row", var("r"))])],
            at([("row", through("F", "at"))]),
            sums("F", ["rid", "AF"]),
        ));
        let one_by_one = index(statement(
            [("t", dimension(table, "row"))],
            vec![
                input("M", &to_table, [("row", var("t"))]),
                input("S", &second, [("row", var("t"))]),
            ],
            at([("col", through("S", "at"))]),
            sums("M", ["n", "x"]),
        ));
        let at_once = index(statement(
            [("r", dimension(rows, "row"))],
            vec![
                input("F", &first, [("row", var("r"))]),
                input("S", &second, [("row", through("F", "at"))]),
            ],
            at([("col", through("S", "at"))]),
            sums("F", ["rid", "AF"]),
        ));
        prop_assert_eq!(evaluate(&dataset, &one_by_one), evaluate(&dataset, &at_once));
    }

    /// Reading a reduction where the index is `NA` gives `NA`, and reducing what matches gives the
    /// empty result, which for these aggregators is a value.
    #[test]
    fn base_change_needs_the_empty_result_where_the_index_field_is_na(
        dataset in generated(250, dataset)
    ) {
        let (rows, cols, table) = (&dataset.rows, &dataset.cols, &dataset.table);
        let row_at = rows.lookup(&["gene".into()], table, "at").unwrap();
        let col_at = cols.lookup(&["pop".into()], table, "at").unwrap();
        let af = || [Expr::field("R", "AF")];
        let by_key = index(statement(
            [("r", dimension(rows, "row"))],
            vec![input("R", &row_at, [("row", var("r"))])],
            at([("row", through("R", "at"))]),
            [("sum", Some("sum"), term(af())), ("mean", Some("mean"), term(af()))],
        ));
        let read = evaluate(&dataset, &index(statement(
            [("c", dimension(cols, "col"))],
            vec![
                input("C", &col_at, [("col", var("c"))]),
                input("N", &by_key, [("row", through("C", "at"))]),
            ],
            at([("col", var("c"))]),
            ["sum", "mean"].map(|name| (name, None, term([Expr::field("N", name)]))),
        )));
        // The pairs whose keys match, which are those that point to the same place.
        let matching = || Expr::apply("==", [Expr::field("T", "name"), Expr::field("R", "gene")]);
        let reduced = evaluate(&dataset, &index(statement(
            [("c", dimension(cols, "col")), ("r", dimension(rows, "row"))],
            vec![
                input("C", &col_at, [("col", var("c"))]),
                input("T", table, [("row", through("C", "at"))]),
                input("R", rows, [("row", var("r"))]),
            ],
            at([("col", var("c"))]),
            [
                ("sum", Some("sum"), weighted(af(), matching())),
                ("mean", Some("mean"), weighted(af(), matching())),
            ],
        )));
        let ModelField::Index(places) = &evaluate(&dataset, &col_at).fields["at"] else {
            panic!("a Lookup makes an index field")
        };
        for (name, empty) in [("sum", 0.0), ("mean", f64::NAN)] {
            let read = values(&read, name).into_iter().zip(places);
            let expected: Vec<Value> = read
                .map(|(value, place)| {
                    assert!(place.is_some() || value.is_na());
                    place.map_or(Value::Float64(empty), |_| value)
                })
                .collect();
            prop_assert_eq!(values(&reduced, name), expected);
        }
    }

    /// Where the factor is `NA`, no product is sent, and the product with the sum is `NA`.
    #[test]
    fn factoring_needs_the_empty_result_where_the_factor_is_na(
        dataset in generated(250, dataset)
    ) {
        let (rows, table) = (&dataset.rows, &dataset.table);
        let found = rows.lookup(&["gene".into()], table, "at").unwrap();
        let times = |x| Expr::apply("*", [x, Expr::field("T", "score")]);
        let inside = index(statement(
            [("r", dimension(rows, "row"))],
            vec![
                input("R", &found, [("row", var("r"))]),
                input("T", table, [("row", through("R", "at"))]),
            ],
            at([("row", through("R", "at"))]),
            [
                ("inside", Some("sum"), term([times(Expr::field("R", "AF"))])),
                ("sum", Some("sum"), term([Expr::field("R", "AF")])),
            ],
        ));
        let both = evaluate(&dataset, &index(statement(
            [("t", dimension(table, "row"))],
            vec![
                input("S", &inside, [("row", var("t"))]),
                input("T", table, [("row", var("t"))]),
            ],
            at([("row", var("t"))]),
            [
                ("inside", None, term([Expr::field("S", "inside")])),
                ("outside", None, term([times(Expr::field("S", "sum"))])),
            ],
        )));
        let scores = values(&evaluate(&dataset, table), "score");
        let expected: Vec<Value> = values(&both, "outside")
            .into_iter()
            .zip(scores)
            .map(|(value, score)| {
                assert_eq!(value.is_na(), score.is_na());
                match value {
                    // The sum of nothing times a negative number is a negative zero.
                    Value::Float64(value) => Value::Float64(value + 0.0),
                    _ => Value::Float64(0.0),
                }
            })
            .collect();
        prop_assert_eq!(values(&both, "inside"), expected);
    }

    #[test]
    fn what_is_known_about_an_index_field_is_true(
        (dataset, action) in generated(700, |c| {
            let dataset = dataset(c);
            let action = action(c, &dataset);
            (dataset, action)
        })
    ) {
        let mut extents = HashMap::new();
        for frame in action.frames() {
            let evaluated = evaluate(&dataset, frame);
            for (role, dimension) in frame.roles() {
                extents.insert(dimension.clone(), evaluated.extents[role]);
            }
            for (name, ty) in frame.fields() {
                let (FieldType::Index(ty), ModelField::Index(places)) =
                    (ty, &evaluated.fields[name])
                else {
                    continue;
                };
                let points_to: Vec<usize> = places.iter().flatten().copied().collect();
                let mut distinct = points_to.clone();
                distinct.sort_unstable();
                distinct.dedup();
                prop_assert!(!ty.one_to_one || distinct.len() == points_to.len());
                prop_assert!(!ty.keeps_order || points_to.is_sorted());
                prop_assert!(!ty.onto || distinct.len() == extents[&ty.into]);
                prop_assert!(!ty.never_na || points_to.len() == places.len());
            }
        }
    }

    /// A line means the same alone as next to others, and the lines of a sum are added. Those of floats would be
    /// added in another order.
    #[test]
    fn lines_do_not_depend_on_each_other(
        (dataset, action) in generated(700, |c| {
            let dataset = dataset(c).with_ragged(c);
            let action = if c.below(2) == 1 {
                action(c, &dataset)
            } else {
                ragged_action(c, &dataset)
            };
            (dataset, action)
        })
    ) {
        for frame in action.frames() {
            let FrameKind::Index(statement) = frame.kind() else {
                continue;
            };
            let together = evaluate(&dataset, frame);
            let is_float = |name: &Name| {
                frame.field(name) == Some(&FieldType::Value(HailType::Float64))
            };
            let outputs = statement.outputs.iter();
            for output in outputs.filter(|by| by.lines.len() == 1 || !is_float(&by.name)) {
                let alone = |line: &Line| {
                    let line = Line { over: line.over.clone(), value: untyped(&line.value) };
                    let own = Output {
                        name: output.name.clone(),
                        aggregator: output.aggregator.clone(),
                        lines: vec![line],
                    };
                    let alone = index(Statement { outputs: vec![own], bare: None });
                    evaluate(&dataset, &alone).fields[&output.name].clone()
                };
                let mut lines = output.lines.iter().map(alone);
                let first = lines.next().expect("it has one");
                let added = lines.fold(first, |sum, line| {
                    let (ModelField::Values(sum), ModelField::Values(line)) = (&sum, &line) else {
                        panic!("a sum has values")
                    };
                    let both = sum.iter().zip(line).map(|both| match both {
                        (Value::Int64(x), Value::Int64(y)) => Value::Int64(x.wrapping_add(*y)),
                        (x, y) => panic!("{x:?} and {y:?} are not sums of integers"),
                    });
                    ModelField::Values(both.collect())
                });
                let found = &together.fields[&output.name];
                prop_assert!(*found == added, "{}: {:?}, and not {:?}\n{}", output.name, found, added, action);
            }
        }
    }

    #[test]
    fn filtering_twice_equals_filtering_by_both(dataset in generated(250, dataset)) {
        let is_case = || Expr::field("this", "is_case");
        let heavy = || Expr::apply(">", [Expr::field("this", "w"), float(0.25)]);
        let cols = &dataset.cols;
        let twice = cols.filter(&is_case(), "up1").unwrap().filter(&heavy(), "up2").unwrap();
        let both = cols.filter(&Expr::apply("&", [is_case(), heavy()]), "up1").unwrap();
        let (kept, expected) = (evaluate(&dataset, &twice), evaluate(&dataset, &both));
        // `up1` was carried through the second filter, and still points into the first dimension.
        for field in ["s", "w", "up1"] {
            prop_assert_eq!(&kept.fields[field], &expected.fields[field]);
        }
        let gathered = index(statement(
            [("c2", dimension(&twice, "col"))],
            vec![
                input("C2", &twice, [("col", var("c2"))]),
                input("C", cols, [("col", through("C2", "up1"))]),
            ],
            at([("col", var("c2"))]),
            [("s", None, term([Expr::field("C", "s")]))],
        ));
        prop_assert_eq!(&evaluate(&dataset, &gathered).fields["s"], &kept.fields["s"]);
    }

    #[test]
    fn a_program_that_cannot_raise_does_not_depend_on_what_errors_become(
        (dataset, action) in generated(500, |c| {
            let dataset = dataset(c);
            let action = action(c, &dataset);
            (dataset, action)
        })
    ) {
        let Action::Collect(frame) = &action;
        let results: Vec<ModelFrame> = [OnError::Raise, OnError::Substitute(1), OnError::Substitute(2)]
            .map(|on_error| try_evaluate(&dataset, frame, on_error).unwrap())
            .into();
        prop_assert_eq!(&results[0], &results[1]);
        prop_assert_eq!(&results[0], &results[2]);
        let cells: usize = results[0].extents.values().product();
        for (name, _) in frame.fields() {
            let length = match &results[0].fields[name] {
                ModelField::Values(values) => values.len(),
                ModelField::Index(places) => places.len(),
            };
            prop_assert_eq!(length, cells);
        }
    }
}

/// Two rows and three columns, with a value for each field that the cases below read.
fn small() -> (Dataset, impl Fn(&Name) -> ModelFrame) {
    let dataset = dataset(&mut crate::testing::Choices::new(vec![]));
    let column = |values: &[Value]| ModelField::Values(values.to_vec());
    let string = |x: &str| Value::Str(x.into());
    let data = move |name: &Name| {
        type Fields<'a> = Vec<(&'a str, ModelField)>;
        let (extents, fields): (Vec<(&str, usize)>, Fields) = match name.as_ref() {
            "R" => (
                vec![("row", 2)],
                vec![
                    ("rid", column(&[Value::Int32(0), Value::Int32(1)])),
                    ("AF", column(&[Value::Float64(0.5), Value::NA])),
                    ("gene", column(&[string("a"), string("b")])),
                ],
            ),
            "C" => (
                vec![("col", 3)],
                vec![
                    ("s", column(&[string("x"), string("y"), string("z")])),
                    ("pop", column(&[string("EUR"), Value::NA, string("EUR")])),
                    (
                        "is_case",
                        column(&[Value::Bool(true), Value::Bool(false), Value::NA]),
                    ),
                    ("w", column(&[0.5, 1.0, 2.0].map(Value::Float64))),
                ],
            ),
            _ => (
                vec![("col", 3), ("row", 2)],
                vec![
                    ("GT", column(&[4, 12, 20, 4, 12, 20].map(Value::Call))),
                    ("DP", column(&[1, 2, 3, 4, 5, 6].map(Value::Int32))),
                    (
                        "y",
                        column(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0].map(Value::Float64)),
                    ),
                ],
            ),
        };
        ModelFrame {
            ragged: vec![],
            extents: extents
                .into_iter()
                .map(|(role, n)| (role.into(), n))
                .collect(),
            fields: fields
                .into_iter()
                .map(|(name, field)| (name.into(), field))
                .collect(),
        }
    };
    (dataset, data)
}

fn eval_small(build: impl Fn(&Dataset) -> Result<Frame, FrameError>) -> ModelFrame {
    let (dataset, data) = small();
    let action = Action::Collect(build(&dataset).unwrap());
    eval(&action, &|_, name| data(name), OnError::Raise).unwrap()
}

#[test]
fn a_filter_keeps_the_coordinates_where_its_condition_is_true() {
    // Not where it is NA.
    let kept = eval_small(|d| d.cols.filter(&Expr::field("this", "is_case"), "up"));
    assert_eq!(kept.extents, BTreeMap::from([("col".into(), 1)]));
    assert_eq!(values(&kept, "s"), [Value::Str("x".into())]);
    assert_eq!(kept.fields["up"], ModelField::Index(vec![Some(0)]));

    let eur = Expr::apply("==", [Expr::field("this", "pop"), string("EUR")]);
    let kept = eval_small(|d| d.cols.filter(&eur, "up"));
    assert_eq!(kept.fields["up"], ModelField::Index(vec![Some(0), Some(2)]));
}

#[test]
fn a_sort_keeps_ties_in_place_and_puts_na_last() {
    let places = |by: &[&str]| {
        let by: Vec<Name> = by.iter().map(|name| (*name).into()).collect();
        let sorted = eval_small(|d| d.cols.sort(&by, "up"));
        let ModelField::Index(up) = &sorted.fields["up"] else {
            panic!("up is an index field")
        };
        let strings = ["x", "y", "z"].map(|x| Value::Str(x.into()));
        let there = up.iter().map(|old| strings[old.unwrap()].clone());
        assert_eq!(values(&sorted, "s"), there.collect::<Vec<_>>());
        up.iter().map(|old| old.unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(places(&[]), [0, 1, 2]);
    assert_eq!(places(&["pop"]), [0, 2, 1]);
    assert_eq!(places(&["is_case"]), [1, 0, 2]);
    assert_eq!(places(&["pop", "is_case"]), [0, 2, 1]);
}

#[test]
fn a_matrix_product_uses_one_dimension_twice() {
    let product = eval_small(|d| {
        let col = || dimension(&d.cols, "col");
        let x = |name, variable| {
            input(
                name,
                &d.entries,
                [("row", var("r")), ("col", var(variable))],
            )
        };
        Frame::index(statement(
            [
                ("r", dimension(&d.rows, "row")),
                ("c", col()),
                ("c2", col()),
            ],
            vec![x("X", "c"), x("X2", "c2")],
            at([("i", var("c")), ("j", var("c2"))]),
            [(
                "k",
                Some("sum"),
                term([Expr::apply(
                    "*",
                    [Expr::field("X", "y"), Expr::field("X2", "y")],
                )]),
            )],
        ))
    });
    // The columns of y are (1, 2), (3, 4) and (5, 6).
    let expected = [5.0, 11.0, 17.0, 11.0, 25.0, 39.0, 17.0, 39.0, 61.0];
    assert_eq!(values(&product, "k"), expected.map(Value::Float64));
}

#[test]
fn a_row_field_is_broadcast_over_the_columns() {
    let scaled = eval_small(|d| {
        Frame::index(statement(
            [
                ("r", dimension(&d.rows, "row")),
                ("c", dimension(&d.cols, "col")),
            ],
            vec![
                input("E", &d.entries, [("row", var("r")), ("col", var("c"))]),
                input("C", &d.cols, [("col", var("c"))]),
            ],
            at([("row", var("r")), ("col", var("c"))]),
            [(
                "z",
                None,
                term([Expr::apply(
                    "*",
                    [Expr::field("E", "y"), Expr::field("C", "w")],
                )]),
            )],
        ))
    });
    let expected = [0.5, 1.0, 3.0, 4.0, 10.0, 12.0];
    assert_eq!(values(&scaled, "z"), expected.map(Value::Float64));
}

#[test]
fn the_lines_of_a_field_are_combined_by_its_aggregator() {
    // The sum of w over all columns, and again over the cases.
    let total = eval_small(|d| {
        let cases = d.cols.filter(&Expr::field("this", "is_case"), "up")?;
        let sum = |frame: &Frame| {
            statement(
                [("c", dimension(frame, "col"))],
                vec![input("C", frame, [("col", var("c"))])],
                at([]),
                [("x", Some("sum"), term([Expr::field("C", "w")]))],
            )
        };
        let mut both = sum(&d.cols);
        let of_cases = sum(&cases).outputs.remove(0);
        both.outputs[0].lines.extend(of_cases.lines);
        Frame::index(both)
    });
    assert_eq!(values(&total, "x"), [Value::Float64(4.0)]);
}

#[test]
fn a_reduction_over_no_coordinates_gives_the_empty_result() {
    let none = eval_small(|d| {
        let never = Expr::Literal(HailType::Bool, Value::Bool(false));
        let none = d.rows.filter(&never, "up")?;
        Frame::index(statement(
            [
                ("r1", dimension(&none, "row")),
                ("c", dimension(&d.cols, "col")),
            ],
            vec![
                input(
                    "E",
                    &d.entries,
                    [("row", through("R1", "up")), ("col", var("c"))],
                ),
                input("R1", &none, [("row", var("r1"))]),
            ],
            at([("col", var("c"))]),
            [
                ("n", Some("count"), term([])),
                ("dp", Some("mean"), term([Expr::field("E", "DP")])),
            ],
        ))
    });
    assert_eq!(values(&none, "n"), [0, 0, 0].map(Value::Int64));
    assert_eq!(values(&none, "dp"), [f64::NAN; 3].map(Value::Float64));
}

#[test]
fn a_failed_expression_raises_or_stands_for_an_unknown_value() {
    let (dataset, data) = small();
    let run = |on_error, pick: fn(Expr) -> Expr| {
        let int = |x| Expr::Literal(HailType::Int32, Value::Int32(x));
        let quotient = Expr::apply("//", [int(6), Expr::field("R", "rid")]);
        let frame = index(statement(
            [("r", dimension(&dataset.rows, "row"))],
            vec![input("R", &dataset.rows, [("row", var("r"))])],
            at([("row", var("r"))]),
            [("x", None, term([quotient]))],
        ));
        let used = index(statement(
            [("r", dimension(&dataset.rows, "row"))],
            vec![input("F", &frame, [("row", var("r"))])],
            at([("row", var("r"))]),
            [("y", None, term([pick(Expr::field("F", "x"))]))],
        ));
        eval(&Action::Collect(used), &|_, name| data(name), on_error)
    };
    let observed = |x: Expr| x;
    let ignored = |_: Expr| Expr::Literal(HailType::Int32, Value::Int32(1));

    assert!(matches!(
        run(OnError::Raise, observed),
        Err(ModelError::Raised(_))
    ));
    // An engine that skips the unused field may succeed, and both substitutes agree on the result.
    assert!(matches!(
        run(OnError::Raise, ignored),
        Err(ModelError::Raised(_))
    ));
    assert_ne!(
        run(OnError::Substitute(1), observed),
        run(OnError::Substitute(2), observed)
    );
    assert_eq!(
        run(OnError::Substitute(1), ignored),
        run(OnError::Substitute(2), ignored)
    );
}

#[test]
fn data_that_is_not_what_the_action_reads_is_an_error() {
    let (dataset, data) = small();
    let read = |change: &dyn Fn(&mut ModelFrame)| {
        let source = |_: &_, name: &Name| {
            let mut frame = data(name);
            change(&mut frame);
            frame
        };
        eval(
            &Action::Collect(dataset.cols.clone()),
            &source,
            OnError::Raise,
        )
    };
    assert!(read(&|_| {}).is_ok());
    let missing = read(&|frame| drop(frame.fields.remove("s")));
    assert_eq!(
        missing.unwrap_err().to_string(),
        "the data of C is wrong: it has no values for s"
    );
    let short = read(&|frame| frame.extents = [("col".into(), 2)].into());
    assert!(matches!(short, Err(ModelError::BadSource { .. })));
}

/// A block has the coordinates from where it starts up to where the next one does, which can be none.
#[test]
fn a_reduction_through_block_of_has_a_value_for_every_block() {
    let (dataset, data) = small();
    let blocks = Dimension::blocks("blocks of col");
    let grid = Grid::new(&dataset.entries, &"col".into(), &blocks).unwrap();
    let sums = index(statement(
        [("c", grid.flat().clone())],
        vec![
            input("C", &dataset.cols, [("col", var("c"))]),
            input("B", grid.block_of(), [("col", var("c"))]),
        ],
        at([("cb", through("B", BLOCK))]),
        [
            ("n", Some("count"), term([])),
            ("w", Some("sum"), term([Expr::field("C", "w")])),
        ],
    ));
    let sums_of = |starts: &[usize]| {
        let split = |flat: &Dimension, into: &Dimension, count: usize| {
            assert_eq!((flat, into, count), (grid.flat(), &blocks, 3));
            starts.to_vec()
        };
        let action = Action::Collect(sums.clone());
        let sums = eval_in_blocks(&action, &|_, name| data(name), &split, OnError::Raise).unwrap();
        (values(&sums, "n"), values(&sums, "w"))
    };
    let expected = |counts: &[i64], sums: &[f64]| {
        let counts = counts.iter().copied().map(Value::Int64);
        let sums = sums.iter().copied().map(Value::Float64);
        (counts.collect::<Vec<_>>(), sums.collect::<Vec<_>>())
    };
    assert_eq!(sums_of(&[]), expected(&[3], &[3.5]));
    assert_eq!(sums_of(&[1]), expected(&[1, 2], &[0.5, 3.0]));
    let with_empty = expected(&[0, 2, 0, 1, 0], &[0.0, 1.5, 0.0, 2.0, 0.0]);
    assert_eq!(sums_of(&[0, 2, 2, 3]), with_empty);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn a_value_is_in_the_interval_that_starts_before_it_and_ends_after(
        (dataset, intervals) in generated(300, |c| dataset(c).with_intervals(c))
    ) {
        let found = dataset.rows.lookup_containing(&"rid".into(), &intervals, "at").unwrap();
        let found = evaluate(&dataset, &found);
        let intervals = evaluate(&dataset, &intervals);
        let (starts, ends) = (values(&intervals, "start"), values(&intervals, "end"));
        let expected = values(&found, "rid").iter().map(|rid| {
            let Value::Int32(rid) = rid else { return None };
            starts.iter().zip(&ends).position(|interval| match interval {
                (Value::Int32(start), Value::Int32(end)) => (start..end).contains(&rid),
                _ => false,
            })
        }).collect::<Vec<_>>();
        prop_assert_eq!(&found.fields["at"], &ModelField::Index(expected));
    }
}

#[test]
fn intervals_that_overlap_are_an_error() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, intervals) = dataset(choices).with_intervals(choices);
    let found = dataset
        .rows
        .lookup_containing(&"rid".into(), &intervals, "at")
        .unwrap();
    let read = |source: &SourceId, frame: &Name| {
        let mut data = dataset.read(source, frame);
        if let Some(ModelField::Values(ends)) = data.fields.get_mut("end") {
            ends.fill(Value::Int32(100));
        }
        data
    };
    let error = eval(&Action::Collect(found), &read, OnError::Raise).unwrap_err();
    assert!(matches!(error, ModelError::Overlap(_)), "{error}");
}
