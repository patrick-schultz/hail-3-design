//! A pipeline of methods means what Hail 2 says it does, and what Hail 2 rejects is an error.

use proptest::prelude::*;

use crate::expr::TypeError;
use crate::frames::{Action, FrameError};
use crate::hail2::{Axis, Expr, Hail2Error, MatrixTable};
use crate::model::{ModelFrame, OnError, eval};
use crate::restrict::restrict;
use crate::testing::frames::{Dataset, dataset};
use crate::testing::hail2::{
    Method, Named, Reference, annotate, field, keep, matrix_table, pipeline, run,
};
use crate::testing::{Choices, generated};
use crate::types::{HailType, Value};

fn evaluate(action: &Action, dataset: &Dataset) -> ModelFrame {
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    eval(action, &read, OnError::Raise).unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn a_pipeline_means_what_hail_2_defines(
        (dataset, methods) in generated(500, |c| {
            let dataset = dataset(c);
            let methods = pipeline(c, &dataset);
            (dataset, methods)
        })
    ) {
        let reference = methods.iter().fold(Reference::new(&dataset), |on, method| on.call(method));
        let mt = run(&methods, &dataset);
        for (axis, table) in [(Axis::Rows, mt.rows()), (Axis::Cols, mt.cols().unwrap())] {
            let (action, expected) = (table.collect(), reference.table(axis));
            prop_assert_eq!(&evaluate(&action, &dataset), &expected, "{}", action);
            let restricted = restrict(&action).unwrap();
            prop_assert_eq!(&evaluate(&restricted, &dataset), &expected, "{}", restricted);
        }
    }
}

fn error(method: &Method) -> Hail2Error {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    method.call(&matrix_table(&dataset)).unwrap_err()
}

#[test]
fn what_hail_2_rejects_is_an_error() {
    let count = || Named::aggregate("count", [], None);
    let entry = annotate(Axis::Rows, "x", field("DP"));
    assert_eq!(
        error(&entry),
        Hail2Error::OutOfScope("DP".into(), Axis::Entries, "annotate_rows")
    );
    assert_eq!(
        error(&keep(Axis::Cols, field("AF"))),
        Hail2Error::OutOfScope("AF".into(), Axis::Rows, "filter_cols")
    );
    assert_eq!(
        error(&annotate(Axis::Rows, "x", field("dp"))),
        Hail2Error::UnknownField("dp".into())
    );
    assert_eq!(
        error(&annotate(Axis::Rows, "rid", field("rid"))),
        Hail2Error::KeyReplaced("rid".into())
    );
    assert_eq!(
        error(&annotate(Axis::Rows, "DP", count())),
        Hail2Error::NameInUse("DP".into(), Axis::Entries)
    );
    assert_eq!(
        error(&annotate(Axis::Entries, "x", count())),
        Hail2Error::CannotAggregate("annotate_entries")
    );
    assert!(matches!(
        error(&keep(Axis::Rows, count())),
        Hail2Error::Frame(FrameError::BadCondition(_))
    ));
}

/// Hail 2 can sort by any type, and a table in another order would be a wrong answer.
#[test]
fn columns_with_a_key_that_cannot_be_sorted_are_not_returned() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let mt = matrix_table(&dataset).key_cols_by(&["w".into()]).unwrap();
    assert!(matches!(mt.cols(), Err(Hail2Error::NotBuilt(_))));
    assert!(mt.key_cols_by(&[]).unwrap().cols().is_ok());
    let unknown = matrix_table(&dataset)
        .key_cols_by(&["t".into()])
        .unwrap_err();
    assert_eq!(unknown, Hail2Error::UnknownField("t".into()));
}

fn small() -> MatrixTable {
    matrix_table(&dataset(&mut Choices::new(vec![4, 3])))
}

#[test]
fn an_aggregation_that_is_written_twice_is_computed_once() {
    let mt = small();
    let mean = || Expr::aggregate("mean", vec![mt.field("DP").unwrap()]).unwrap();
    let twice = Expr::apply("+", vec![mean(), mean()]).unwrap();
    let mt = mt.annotate_rows(&[("x".into(), twice)]).unwrap();
    let action = mt.rows().collect().to_string();
    assert_eq!(action.matches("mean").count(), 1, "{action}");
}

/// Reading the new field would be a wrong answer.
#[test]
fn a_field_is_of_the_matrix_table_it_was_read_from() {
    let mt = small();
    let old = mt.field("AF").unwrap();
    let zero = Expr::literal(HailType::Float64, Value::Float64(0.0)).unwrap();
    let above = Expr::apply(">", vec![old, zero.clone()]).unwrap();
    let new = mt.annotate_rows(&[("AF".into(), zero)]).unwrap();
    assert_eq!(
        new.filter_rows(&above, true).unwrap_err(),
        Hail2Error::OtherDataset("AF".into(), "filter_rows")
    );
    // The rows did not change here, so it is still one of their fields.
    let count = Expr::aggregate("count", vec![]).unwrap();
    let new = mt.annotate_cols(&[("n".into(), count)]).unwrap();
    assert!(new.filter_rows(&above, true).is_ok());
}

#[test]
fn a_type_error_is_found_where_the_expression_is_made() {
    let af = small().field("AF").unwrap();
    let text = Expr::literal(HailType::Str, Value::Str("x".into())).unwrap();
    assert!(matches!(
        Expr::apply("+", vec![af.clone(), text]),
        Err(TypeError::NoSuchFunction { .. })
    ));
    assert!(matches!(
        count().filter(&af),
        Err(Hail2Error::Frame(FrameError::BadCondition(_)))
    ));
}

fn count() -> Expr {
    Expr::aggregate("count", vec![]).unwrap()
}

/// `hl.agg.filter(a, hl.agg.filter(b, x))`, where `x` has two aggregations.
#[test]
fn a_filter_is_of_every_aggregation_in_an_expression() {
    let mt = small();
    let above = |least| {
        let least = Expr::literal(HailType::Int32, Value::Int32(least)).unwrap();
        Expr::apply(">", vec![mt.field("DP").unwrap(), least]).unwrap()
    };
    let sum = Expr::aggregate("sum", vec![mt.field("DP").unwrap()]).unwrap();
    let both = Expr::apply("+", vec![count(), sum]).unwrap();
    let filtered = both.filter(&above(1)).unwrap().filter(&above(0)).unwrap();
    let mt = mt.annotate_rows(&[("x".into(), filtered)]).unwrap();
    let action = mt.rows().collect().to_string();
    assert_eq!(
        action
            .matches("((E.DP[row, col] > 0) & (E.DP[row, col] > 1))")
            .count(),
        2,
        "{action}"
    );
    assert_eq!(
        above(1).filter(&above(0)).unwrap_err(),
        Hail2Error::NothingToFilter
    );
}

#[test]
fn numbers_of_different_types_are_converted_to_one_that_holds_both() {
    let of = |ty: HailType, value| Expr::literal(ty, value).unwrap();
    let small = || of(HailType::Int32, Value::Int32(1));
    let large = || of(HailType::Int64, Value::Int64(1));
    let real = || of(HailType::Float64, Value::Float64(0.5));
    let sum = |a, b| Expr::apply("+", vec![a, b]).unwrap().ty().clone();
    assert_eq!(sum(small(), small()), HailType::Int32);
    assert_eq!(sum(small(), large()), HailType::Int64);
    assert_eq!(sum(large(), real()), HailType::Float64);
    let yes = of(HailType::Bool, Value::Bool(true));
    let either = Expr::if_else(yes.clone(), small(), real()).unwrap();
    assert_eq!(*either.ty(), HailType::Float64);
    assert!(Expr::if_else(yes.clone(), yes, real()).is_err());
}
