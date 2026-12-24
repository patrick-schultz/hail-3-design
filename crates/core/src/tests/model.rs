//! Hand-written cases for each form, the laws a statement and a Compact obey, and the tracer's
//! pipeline against plain loops.

use std::collections::{BTreeMap, HashMap};

use proptest::prelude::*;

use crate::expr::Expr;
use crate::frames::{Action, Body, FieldType, Frame, FrameError, ScheduledAction, Statement};
use crate::model::{ModelError, ModelField, ModelFrame, OnError, eval};
use crate::testing::frames::{
    Dataset, action, at, dataset, dimension, input, statement, term, through, var, weighted,
};
use crate::testing::{generated, scheduled};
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
        .compact(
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
        let kept = rows.compact(&keep, up).unwrap();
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
    fn the_tracer_pipeline_scheduled_by_hand_means_the_same(dataset in generated(250, dataset)) {
        let (rows, cols) = tracer(&dataset);
        let stored = [&dataset.rows, &dataset.cols, &dataset.entries];
        let (by_hand_rows, by_hand_cols) = scheduled::tracer(stored, 0.5, 0.6);
        let meaning = |action: &ScheduledAction| {
            let Action::Collect(frame) = action.meaning().unwrap();
            evaluate(&dataset, &frame)
        };
        for (frame, by_hand, fields) in
            [(rows, by_hand_rows, ["rid", "cr"]), (cols, by_hand_cols, ["s", "dp"])]
        {
            let (expected, scheduled) = (evaluate(&dataset, &frame), meaning(&by_hand));
            for field in fields {
                prop_assert_eq!(&expected.fields[field], &scheduled.fields[field]);
            }
        }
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
        let cases = dataset.cols.compact(&is_case("this"), "up").unwrap();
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
        let cases = dataset.cols.compact(&Expr::field("this", "is_case"), "up").unwrap();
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
        let c1 = cols.compact(&Expr::field("this", "is_case"), "up").unwrap();
        let heavy = Expr::apply(">", [Expr::field("this", "w"), float(0.25)]);
        let c2 = c1.compact(&heavy, "up2").unwrap();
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
            }
        }
    }

    #[test]
    fn filtering_twice_equals_filtering_by_both(dataset in generated(250, dataset)) {
        let is_case = || Expr::field("this", "is_case");
        let heavy = || Expr::apply(">", [Expr::field("this", "w"), float(0.25)]);
        let cols = &dataset.cols;
        let twice = cols.compact(&is_case(), "up1").unwrap().compact(&heavy(), "up2").unwrap();
        let both = cols.compact(&Expr::apply("&", [is_case(), heavy()]), "up1").unwrap();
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
fn a_compact_keeps_the_coordinates_where_its_condition_is_true() {
    // Not where it is NA.
    let kept = eval_small(|d| d.cols.compact(&Expr::field("this", "is_case"), "up"));
    assert_eq!(kept.extents, BTreeMap::from([("col".into(), 1)]));
    assert_eq!(values(&kept, "s"), [Value::Str("x".into())]);
    assert_eq!(kept.fields["up"], ModelField::Index(vec![Some(0)]));

    let eur = Expr::apply("==", [Expr::field("this", "pop"), string("EUR")]);
    let kept = eval_small(|d| d.cols.compact(&eur, "up"));
    assert_eq!(kept.fields["up"], ModelField::Index(vec![Some(0), Some(2)]));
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
fn branches_are_combined_by_the_aggregator() {
    // The sum of w over all columns, and again over the cases.
    let total = eval_small(|d| {
        let cases = d.cols.compact(&Expr::field("this", "is_case"), "up")?;
        let sum = |frame: &Frame| {
            statement(
                [("c", dimension(frame, "col"))],
                vec![input("C", frame, [("col", var("c"))])],
                at([]),
                [("x", Some("sum"), term([Expr::field("C", "w")]))],
            )
        };
        let mut both = sum(&d.cols);
        both.branches.extend(sum(&cases).branches);
        Frame::index(both)
    });
    assert_eq!(values(&total, "x"), [Value::Float64(4.0)]);
}

#[test]
fn a_reduction_over_no_coordinates_gives_the_empty_result() {
    let none = eval_small(|d| {
        let never = Expr::Literal(HailType::Bool, Value::Bool(false));
        let none = d.rows.compact(&never, "up")?;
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
