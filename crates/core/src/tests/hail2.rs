//! A pipeline of methods means what Hail 2 says it does, and what Hail 2 rejects is an error.

use proptest::prelude::*;

use crate::expr;
use crate::frames::{Action, FrameError};
use crate::hail2::{Axis, Expr, Hail2Error};
use crate::model::{ModelFrame, OnError, eval};
use crate::restrict::restrict;
use crate::testing::frames::{Dataset, dataset};
use crate::testing::hail2::{
    Method, Reference, annotate, field, keep, matrix_table, pipeline, run,
};
use crate::testing::{Choices, generated};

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
    let count = || Expr::aggregate("count", [], None);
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

/// Hail 2 sorts them, and a table in another order would be a wrong answer.
#[test]
fn columns_with_a_key_are_not_returned_yet() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let mt = matrix_table(&dataset).key_cols_by(&["s".into()]).unwrap();
    assert!(matches!(mt.cols(), Err(Hail2Error::NotBuilt(_))));
    assert!(mt.key_cols_by(&[]).unwrap().cols().is_ok());
    let unknown = matrix_table(&dataset)
        .key_cols_by(&["t".into()])
        .unwrap_err();
    assert_eq!(unknown, Hail2Error::UnknownField("t".into()));
}

#[test]
fn an_aggregation_that_is_written_twice_is_computed_once() {
    let count = || Expr::aggregate("count", [], None);
    let twice = Expr::combine([count(), count()], |[a, b]| expr::Expr::apply("+", [a, b]));
    assert_eq!(twice.aggregations().len(), 1);
}
