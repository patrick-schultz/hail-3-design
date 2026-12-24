use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use arrow::array::RecordBatch;
use arrow::datatypes::{Field, Schema};
use datafusion_common::Column;
use datafusion_expr::Expr as DfExpr;
use proptest::prelude::*;

use crate::expr::{Env, EvalError, Expr, FieldRef, TypeError, TypedExpr, check, eval, translate};
use crate::functions::evaluate;
use crate::testing::exprs::{self, Shape};
use crate::testing::{Choices, generated, values};
use crate::types::{HailType, Name, Value, from_arrow, to_arrow};

type Row = BTreeMap<FieldRef, Value>;

fn env(fields: &[(FieldRef, HailType)]) -> Env {
    let mut env = Env::default();
    for (field, ty) in fields {
        env.bind(field.clone(), ty.clone(), BTreeSet::from(["r".into()]));
    }
    env
}

fn int(x: i32) -> Expr {
    Expr::Literal(HailType::Int32, Value::Int32(x))
}

fn na(ty: HailType) -> Expr {
    Expr::Literal(ty, Value::NA)
}

fn eval_constant(expr: &Expr) -> Result<Value, EvalError> {
    eval(&check(expr, &Env::default()).unwrap(), &|_| unreachable!())
}

#[derive(Debug)]
struct Case {
    fields: Vec<(FieldRef, HailType)>,
    expr: TypedExpr,
    rows: Vec<Row>,
}

/// An expression over a few fields, and rows to evaluate it on.
fn case(choices: &mut Choices, may_raise: bool) -> Case {
    let mut fields = vec![
        (FieldRef::new("R", "x"), HailType::Int32),
        (FieldRef::new("R", "y"), HailType::Float64),
        (FieldRef::new("C", "p"), HailType::Bool),
        (FieldRef::new("E", "GT"), HailType::Call),
    ];
    for name in ["a", "b"] {
        fields.push((FieldRef::new("E", name), values::hail_type(choices, 1)));
    }
    let ty = if choices.below(2) == 0 {
        values::hail_type(choices, 1)
    } else {
        choices.pick(&fields).1.clone()
    };
    let shape = Shape {
        depth: 3,
        may_raise,
    };
    let expr = exprs::expr(choices, &fields, &ty, shape);
    let expr = check(&expr, &env(&fields)).expect("a generated expression type-checks");
    let rows = (0..=choices.below(5))
        .map(|_| {
            let value =
                |(field, ty): &(FieldRef, HailType)| (field.clone(), values::value(choices, ty));
            fields.iter().map(value).collect()
        })
        .collect();
    Case { fields, expr, rows }
}

fn eval_row(expr: &TypedExpr, row: &Row) -> Result<Value, EvalError> {
    eval(expr, &|field| row[field].clone())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    #[test]
    fn a_batch_gives_what_eval_gives_for_each_row(case in generated(120, |c| case(c, false))) {
        let (names, columns): (Vec<Field>, Vec<_>) = case
            .fields
            .iter()
            .map(|(field, ty)| {
                let column: Vec<Value> = case.rows.iter().map(|row| row[field].clone()).collect();
                (Field::new(field.to_string(), ty.arrow(), true), to_arrow(ty, &column))
            })
            .unzip();
        let batch = RecordBatch::try_new(Arc::new(Schema::new(names)), columns).unwrap();
        let translated = translate(&case.expr, &|field| {
            DfExpr::Column(Column::from_name(field.to_string()))
        });
        let array = evaluate(&translated, &batch).unwrap();
        let one_by_one: Vec<Value> =
            case.rows.iter().map(|row| eval_row(&case.expr, row).unwrap()).collect();
        prop_assert_eq!(from_arrow(case.expr.ty(), array.as_ref()), one_by_one);
    }

    #[test]
    fn only_the_fields_read_matter(
        (case, other) in generated(160, |c| (case(c, false), case(c, false)))
    ) {
        let read = case.expr.fields_read();
        let row = &case.rows[0];
        let mut changed = row.clone();
        for (field, ty) in &case.fields {
            if !read.contains(field) {
                let same_type = other.fields.iter().find(|(_, other_ty)| other_ty == ty);
                changed.insert(
                    field.clone(),
                    same_type.map_or(Value::NA, |(other_field, _)| other.rows[0][other_field].clone()),
                );
            }
        }
        prop_assert_eq!(eval_row(&case.expr, row), eval_row(&case.expr, &changed));
    }

    #[test]
    fn a_strict_field_makes_the_result_missing(case in generated(120, |c| case(c, false))) {
        for (field, _) in &case.fields {
            if case.expr.strict_in(field) {
                let mut row = case.rows[0].clone();
                row.insert(field.clone(), Value::NA);
                prop_assert_eq!(eval_row(&case.expr, &row).unwrap(), Value::NA, "{}", field);
            }
        }
    }
}

/// Evaluate an expression over `R.x` and `R.y` on a whole batch.
fn eval_batch(expr: &Expr, rows: &[(i32, i32)]) -> Result<Vec<Value>, String> {
    let fields = [
        (FieldRef::new("R", "x"), HailType::Int32),
        (FieldRef::new("R", "y"), HailType::Int32),
    ];
    let expr = check(expr, &env(&fields)).unwrap();
    let column = |pick: fn(&(i32, i32)) -> i32| {
        let column: Vec<Value> = rows.iter().map(|row| Value::Int32(pick(row))).collect();
        to_arrow(&HailType::Int32, &column)
    };
    let batch = RecordBatch::try_from_iter([("R.x", column(|r| r.0)), ("R.y", column(|r| r.1))]);
    let translated = translate(&expr, &|field| {
        DfExpr::Column(Column::from_name(field.to_string()))
    });
    let array = evaluate(&translated, &batch.unwrap()).map_err(|error| error.to_string())?;
    Ok(from_arrow(expr.ty(), array.as_ref()))
}

#[test]
fn a_branch_that_is_not_taken_does_not_raise() {
    let (x, y) = (|| Expr::field("R", "x"), || Expr::field("R", "y"));
    let quotient = || Expr::apply("//", [x(), y()]);
    let y_is_zero = || Expr::apply("==", [y(), int(0)]);
    let rows = [(7, 2), (7, 0), (-7, 2), (0, 0), (9, 3)];
    let ints = |xs: [i32; 5]| Ok(xs.map(Value::Int32).to_vec());

    assert!(eval_batch(&quotient(), &rows).is_err());

    let guarded = Expr::if_else(y_is_zero(), int(100), quotient());
    assert_eq!(eval_batch(&guarded, &rows), ints([3, 100, -4, 100, 3]));

    // coalesce(if y == 0 then x else NA, x // y)
    let first = Expr::if_else(y_is_zero(), x(), na(HailType::Int32));
    let coalesced = Expr::apply("coalesce", [first, quotient()]);
    assert_eq!(eval_batch(&coalesced, &rows), ints([3, 7, -4, 0, 3]));

    // Two branches share the expression that raises, and a third row takes neither.
    let x_is_negative = Expr::apply("<", [x(), int(0)]);
    let inner = Expr::if_else(
        x_is_negative,
        Expr::apply("+", [quotient(), int(1)]),
        quotient(),
    );
    let shared = Expr::if_else(y_is_zero(), int(100), inner);
    assert_eq!(eval_batch(&shared, &rows), ints([3, 100, -3, 100, 3]));
}

#[test]
fn a_missing_condition_gives_missing_and_not_the_second_branch() {
    let chosen = |condition| eval_constant(&Expr::if_else(condition, int(1), int(2)));
    let bool = |x| Expr::Literal(HailType::Bool, Value::Bool(x));
    assert_eq!(chosen(bool(true)), Ok(Value::Int32(1)));
    assert_eq!(chosen(bool(false)), Ok(Value::Int32(2)));
    assert_eq!(chosen(na(HailType::Bool)), Ok(Value::NA));
}

#[test]
fn a_field_of_a_missing_struct_is_missing() {
    let ty = HailType::Struct(vec![(Name::from("a"), HailType::Int32)]);
    let get = |base| eval_constant(&Expr::GetField(Box::new(base), "a".into()));
    assert_eq!(get(na(ty)), Ok(Value::NA));
    assert_eq!(
        get(Expr::Struct(vec![("a".into(), int(3))])),
        Ok(Value::Int32(3))
    );
}

#[test]
fn an_expression_varies_along_the_variables_of_the_fields_it_reads() {
    // The two sides of a matrix product read one field under two variables.
    let mut env = Env::default();
    for (input, variable) in [("X", "c"), ("X2", "c2")] {
        let varies = BTreeSet::from(["r".into(), variable.into()]);
        env.bind(FieldRef::new(input, "x"), HailType::Float64, varies);
    }
    let product = Expr::apply("*", [Expr::field("X", "x"), Expr::field("X2", "x")]);
    let expected = BTreeSet::from(["c".into(), "c2".into(), "r".into()]);
    assert_eq!(check(&product, &env).unwrap().varies(), &expected);
    assert!(check(&int(1), &env).unwrap().varies().is_empty());
}

#[test]
fn an_expression_that_does_not_type_check_says_why() {
    let rejected = |expr| check(&expr, &Env::default()).unwrap_err();
    let string = || Expr::Literal(HailType::Str, Value::Str("a".into()));
    assert_eq!(
        rejected(Expr::field("R", "x")),
        TypeError::UnknownField(FieldRef::new("R", "x"))
    );
    assert_eq!(
        rejected(Expr::apply("+", [int(1), string()])).to_string(),
        "no function +(int32, str) exists"
    );
    assert_eq!(
        rejected(Expr::Literal(HailType::Str, Value::Int32(1))).to_string(),
        "1 is not a value of type str"
    );
    assert_eq!(
        rejected(Expr::if_else(int(1), int(1), int(1))),
        TypeError::BadCondition(HailType::Int32)
    );
    assert_eq!(
        rejected(Expr::if_else(na(HailType::Bool), int(1), string())),
        TypeError::BranchesDiffer(HailType::Int32, HailType::Str)
    );
    assert_eq!(
        rejected(Expr::GetField(int(1).into(), "a".into())),
        TypeError::NoSuchStructField {
            ty: HailType::Int32,
            field: "a".into()
        }
    );
    let repeated = vec![("a".into(), int(1)), ("a".into(), int(2))];
    assert_eq!(
        rejected(Expr::Struct(repeated)),
        TypeError::RepeatedField("a".into())
    );
}

#[test]
fn an_expression_prints_as_it_would_be_written() {
    let fields = [
        (FieldRef::new("R", "AF"), HailType::array(HailType::Float64)),
        (FieldRef::new("R", "x"), HailType::Int32),
    ];
    let af = Expr::apply("[]", [Expr::field("R", "AF"), int(0)]);
    let common = Expr::apply(
        ">",
        [af, Expr::Literal(HailType::Float64, Value::Float64(0.01))],
    );
    let expr = Expr::if_else(common, Expr::field("R", "x"), na(HailType::Int32));
    assert_eq!(
        check(&expr, &env(&fields)).unwrap().to_string(),
        "(if (R.AF[0] > 0.01) then R.x else NA)"
    );
}
