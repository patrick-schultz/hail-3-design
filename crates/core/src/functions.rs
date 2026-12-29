//! Every scalar function, defined once, as the DataFusion expression it becomes.
//!
//! Most functions are a DataFusion function or a short composition of them, and nothing is
//! reimplemented. The few that DataFusion lacks are Arrow kernels in the children of this module.
//!
//! Argument types have to match a signature exactly. Hail's implicit conversions, such as int32 to
//! float64 in `x + 0.5`, are inserted by the front end with `to_int64` and `to_float64`.

mod call;
pub mod lists;
pub mod runs;

use std::sync::{Arc, LazyLock};

use arrow::array::{ArrayRef, RecordBatch};
use arrow::datatypes::DataType;
use datafusion_common::{DFSchema, Result, ScalarValue};
use datafusion_expr::execution_props::ExecutionProps;
use datafusion_expr::physical_planning_context::PhysicalPlanningContext;
use datafusion_expr::{Expr as DfExpr, HigherOrderUDF, ScalarUDF, cast, lit, when};
use datafusion_functions::math::expr_fn::{isnan, sqrt};
use datafusion_functions_nested::expr_fn::{array_element, array_length};
use datafusion_physical_expr::create_physical_expr;

use crate::types::{HailType, Value, to_arrow};

/// One scalar function and what is declared about it.
///
/// A missing declaration is always safe. A false one can silently drop values from a plan.
#[derive(Debug)]
pub struct ScalarFunction {
    pub name: &'static str,
    /// The result type for these argument types, or `None` if the function does not take them.
    pub signature: fn(&[HailType]) -> Option<HailType>,
    /// Per argument: an `NA` there makes the result `NA`. Its length is the number of arguments.
    pub strict: &'static [bool],
    pub annihilators: &'static [Annihilator],
    /// Declared only when true of every input.
    pub never_raises: bool,
    /// The DataFusion form, given the argument types and the translated arguments.
    pub build: fn(&[HailType], Vec<DfExpr>) -> DfExpr,
}

/// Where argument `argument` is `value`, the result is `result` whatever the others are, even `NA`.
#[derive(Debug)]
pub struct Annihilator {
    pub argument: usize,
    pub value: Value,
    pub result: Value,
}

/// A comparison. `$with_nan` is its result where either side is NaN.
macro_rules! comparison {
    ($name:literal, $accepts:expr, |$a:ident, $b:ident| $compare:expr, $with_nan:literal) => {
        ScalarFunction {
            name: $name,
            signature: |args| same(args).filter(|ty| $accepts(ty)).map(|_| HailType::Bool),
            strict: BOTH,
            annihilators: &[],
            never_raises: true,
            build: |types, args| {
                binary(args, |a, b| {
                    let compared = {
                        let ($a, $b) = (a.clone(), b.clone());
                        $compare
                    };
                    if types[0].is_float() {
                        with_nan(a, b, compared, $with_nan)
                    } else {
                        compared
                    }
                })
            },
        }
    };
}

const BOTH: &[bool] = &[true, true];

static REGISTRY: &[ScalarFunction] = &[
    arithmetic("+", |_, args| binary(args, |a, b| a + b)),
    arithmetic("-", |_, args| binary(args, |a, b| a - b)),
    arithmetic("*", |_, args| binary(args, |a, b| a * b)),
    ScalarFunction {
        name: "/",
        signature: |args| match same(args)? {
            HailType::Int32 | HailType::Int64 => Some(HailType::Float64),
            ty if ty.is_float() => Some(ty.clone()),
            _ => None,
        },
        strict: BOTH,
        annihilators: &[],
        never_raises: true,
        build: |types, args| {
            binary(args, |a, b| {
                if types[0].is_integer() {
                    cast(a, DataType::Float64) / cast(b, DataType::Float64)
                } else {
                    a / b
                }
            })
        },
    },
    ScalarFunction {
        name: "//",
        signature: |args| same(args).filter(|ty| ty.is_integer()).cloned(),
        strict: BOTH,
        annihilators: &[],
        never_raises: false,
        // SQL division truncates, and Hail's rounds down. The least integer divided by -1 wraps in
        // Hail and is an error in DataFusion.
        build: |types, args| {
            binary(args, |a, b| {
                let int = |value| typed(&types[0], value);
                let remainder = a.clone() % b.clone();
                let rounded_up = remainder
                    .clone()
                    .not_eq(int(0))
                    .and(remainder.lt(int(0)).not_eq(b.clone().lt(int(0))));
                let quotient = a.clone() / b.clone();
                if_else(
                    b.eq(int(-1)),
                    int(0) - a,
                    if_else(rounded_up, quotient.clone() - int(1), quotient),
                )
            })
        },
    },
    comparison!("==", equatable, |a, b| a.eq(b), false),
    comparison!("!=", equatable, |a, b| a.not_eq(b), true),
    comparison!("<", HailType::is_numeric, |a, b| a.lt(b), false),
    comparison!("<=", HailType::is_numeric, |a, b| a.lt_eq(b), false),
    comparison!(">", HailType::is_numeric, |a, b| a.gt(b), false),
    comparison!(">=", HailType::is_numeric, |a, b| a.gt_eq(b), false),
    ScalarFunction {
        name: "&",
        signature: |args| same(args).filter(|ty| **ty == HailType::Bool).cloned(),
        strict: &[false, false],
        annihilators: &[
            Annihilator {
                argument: 0,
                value: Value::Bool(false),
                result: Value::Bool(false),
            },
            Annihilator {
                argument: 1,
                value: Value::Bool(false),
                result: Value::Bool(false),
            },
        ],
        never_raises: true,
        build: |_, args| binary(args, DfExpr::and),
    },
    ScalarFunction {
        name: "|",
        signature: |args| same(args).filter(|ty| **ty == HailType::Bool).cloned(),
        strict: &[false, false],
        annihilators: &[
            Annihilator {
                argument: 0,
                value: Value::Bool(true),
                result: Value::Bool(true),
            },
            Annihilator {
                argument: 1,
                value: Value::Bool(true),
                result: Value::Bool(true),
            },
        ],
        never_raises: true,
        build: |_, args| binary(args, DfExpr::or),
    },
    ScalarFunction {
        name: "~",
        signature: |args| (args == [HailType::Bool]).then_some(HailType::Bool),
        strict: &[true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| !unary(args),
    },
    ScalarFunction {
        name: "is_defined",
        signature: |args| (args.len() == 1).then_some(HailType::Bool),
        strict: &[false],
        annihilators: &[],
        never_raises: true,
        build: |_, args| unary(args).is_not_null(),
    },
    ScalarFunction {
        // A conditional: the second argument is evaluated only where the first is `NA`.
        name: "coalesce",
        signature: |args| same(args).cloned(),
        strict: &[false, false],
        annihilators: &[],
        never_raises: true,
        build: |_, args| binary(args, |a, b| if_else(a.clone().is_not_null(), a, b)),
    },
    ScalarFunction {
        name: "sqrt",
        signature: |args| (args == [HailType::Float64]).then_some(HailType::Float64),
        strict: &[true],
        annihilators: &[],
        never_raises: true,
        // DataFusion raises on a negative number, and Hail has NaN.
        build: |_, args| {
            let of = unary(args);
            sqrt(if_else(of.clone().lt(lit(0.0)), lit(f64::NAN), of))
        },
    },
    ScalarFunction {
        name: "to_int64",
        signature: |args| match args {
            [ty] if ty.is_integer() => Some(HailType::Int64),
            _ => None,
        },
        strict: &[true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| cast(unary(args), DataType::Int64),
    },
    ScalarFunction {
        name: "to_float64",
        signature: |args| match args {
            [ty] if ty.is_numeric() => Some(HailType::Float64),
            _ => None,
        },
        strict: &[true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| cast(unary(args), DataType::Float64),
    },
    ScalarFunction {
        name: "len",
        signature: |args| match args {
            [HailType::Array(_)] => Some(HailType::Int32),
            _ => None,
        },
        strict: &[true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| cast(array_length(unary(args)), DataType::Int32),
    },
    ScalarFunction {
        // `NA` out of bounds, where Hail 2 raises. A negative index counts from the end.
        name: "[]",
        signature: |args| match args {
            [HailType::Array(element), HailType::Int32] => Some(element.as_ref().clone()),
            _ => None,
        },
        strict: BOTH,
        annihilators: &[],
        never_raises: true,
        build: |_, args| {
            binary(args, |array, index| {
                let index = cast(index, DataType::Int64);
                // DataFusion counts from 1, and raises on an index past the end of int32.
                let from_one = if_else(
                    index.clone().gt_eq(lit(0_i64)),
                    if_else(
                        index.clone().lt(lit(i64::from(i32::MAX))),
                        index.clone() + lit(1_i64),
                        lit(ScalarValue::Int64(None)),
                    ),
                    index,
                );
                array_element(array, from_one)
            })
        },
    },
    ScalarFunction {
        name: "n_alt_alleles",
        signature: |args| (args == [HailType::Call]).then_some(HailType::Int32),
        strict: &[true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| call::udf(call::Of::NAltAlleles).call(args),
    },
    ScalarFunction {
        name: "is_het",
        signature: |args| (args == [HailType::Call]).then_some(HailType::Bool),
        strict: &[true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| call::udf(call::Of::IsHet).call(args),
    },
    ScalarFunction {
        name: "is_hom_var",
        signature: |args| (args == [HailType::Call]).then_some(HailType::Bool),
        strict: &[true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| call::udf(call::Of::IsHomVar).call(args),
    },
    ScalarFunction {
        // `NA` where the call has an allele that the list does not, where Hail 2 raises. A call without
        // alternate alleles does not read the list, so it is not strict in it.
        name: "lgt_to_gt",
        signature: |args| {
            let takes = [HailType::Call, HailType::array(HailType::Int32)];
            (args == takes).then_some(HailType::Call)
        },
        strict: &[true, false],
        annihilators: &[],
        never_raises: true,
        build: |_, args| call::udf(call::Of::LgtToGt).call(args),
    },
    ScalarFunction {
        name: "allele_kinds",
        signature: |args| {
            let strings = HailType::array(HailType::Str);
            (args == [strings.clone()]).then_some(strings)
        },
        strict: &[true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| call::udf(call::Of::AlleleKinds).call(args),
    },
    ScalarFunction {
        name: "n_singletons",
        signature: |args| {
            (args == [HailType::Call, HailType::array(HailType::Int64)]).then_some(HailType::Int32)
        },
        strict: &[true, true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| call::udf(call::Of::NSingletons).call(args),
    },
    ScalarFunction {
        name: "n_singletons_of_kind",
        signature: |args| {
            let takes = [
                HailType::Call,
                HailType::array(HailType::Int64),
                HailType::array(HailType::Str),
                HailType::Str,
            ];
            (args == takes).then_some(HailType::Int32)
        },
        strict: &[true, true, true, true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| call::udf(call::Of::NSingletonsOfKind).call(args),
    },
    ScalarFunction {
        name: "n_of_kind",
        signature: |args| {
            let takes = [
                HailType::Call,
                HailType::array(HailType::Str),
                HailType::Str,
            ];
            (args == takes).then_some(HailType::Int32)
        },
        strict: &[true, true, true],
        annihilators: &[],
        never_raises: true,
        build: |_, args| call::udf(call::Of::NOfKind).call(args),
    },
];

pub fn registry() -> &'static [ScalarFunction] {
    REGISTRY
}

/// Find a function that takes these argument types, and its result type.
pub fn resolve(name: &str, args: &[HailType]) -> Option<(&'static ScalarFunction, HailType)> {
    REGISTRY
        .iter()
        .filter(|function| function.name == name && function.strict.len() == args.len())
        .find_map(|function| (function.signature)(args).map(|result| (function, result)))
}

/// Our own functions, for registration with a session.
pub fn udfs() -> Vec<Arc<ScalarUDF>> {
    let of_calls = call::ALL.into_iter().map(call::udf);
    of_calls
        .chain([
            lists::take_places_udf(),
            lists::take_place_udf(),
            lists::search_udf(),
            lists::searchsorted_udf(),
            lists::places_of_udf(),
            lists::unshared_udf(),
            lists::tile_or_udf(),
            lists::transposed_udf(),
            runs::runs_of_udf(),
            runs::intersect_udf(),
        ])
        .collect()
}

/// Our own functions that take a lambda.
pub fn higher_order_udfs() -> Vec<Arc<HigherOrderUDF>> {
    vec![lists::zip_map_udf()]
}

/// A constant.
pub fn literal(ty: &HailType, value: &Value) -> DfExpr {
    let array = to_arrow(ty, std::slice::from_ref(value));
    let scalar = ScalarValue::try_from_array(&array, 0)
        .expect("every type of ours is also a DataFusion scalar");
    lit(scalar)
}

/// `then` where the condition holds and `otherwise` where it does not. A condition that is `NULL`
/// counts as false. Each branch is evaluated only on the rows that take it.
pub fn if_else(condition: DfExpr, then: DfExpr, otherwise: DfExpr) -> DfExpr {
    when(condition, then)
        .otherwise(otherwise)
        .expect("a CASE with one branch is well formed")
}

/// Evaluate a DataFusion expression on one batch, with no plan and no session.
///
/// The types have to match exactly, since no analyzer rule runs first.
pub fn evaluate(expr: &DfExpr, batch: &RecordBatch) -> Result<ArrayRef> {
    static PROPS: LazyLock<ExecutionProps> = LazyLock::new(ExecutionProps::new);
    let schema = DFSchema::try_from(batch.schema())?;
    create_physical_expr(expr, &schema, &PROPS, &PhysicalPlanningContext::default())?
        .evaluate(batch)?
        .into_array(batch.num_rows())
}

const fn arithmetic(
    name: &'static str,
    build: fn(&[HailType], Vec<DfExpr>) -> DfExpr,
) -> ScalarFunction {
    ScalarFunction {
        name,
        signature: |args| same(args).filter(|ty| ty.is_numeric()).cloned(),
        strict: BOTH,
        annihilators: &[],
        never_raises: true,
        build,
    }
}

fn same(args: &[HailType]) -> Option<&HailType> {
    match args {
        [a, b] if a == b => Some(a),
        _ => None,
    }
}

fn equatable(ty: &HailType) -> bool {
    ty.is_numeric() || matches!(ty, HailType::Bool | HailType::Str | HailType::Call)
}

/// Give a comparison of floats the IEEE result where either side is NaN. DataFusion orders NaN
/// above every number and has it equal itself.
///
/// Against a constant that is a number this only adds a conjunct, so `af > 0.01` can still be
/// pushed to a scan.
fn with_nan(a: DfExpr, b: DfExpr, compared: DfExpr, result: bool) -> DfExpr {
    let number = |expr: &DfExpr| match expr {
        DfExpr::Literal(ScalarValue::Float32(Some(x)), _) => !x.is_nan(),
        DfExpr::Literal(ScalarValue::Float64(Some(x)), _) => !x.is_nan(),
        _ => false,
    };
    let add = |compared: DfExpr, is_nan: DfExpr| {
        if result {
            compared.or(is_nan)
        } else {
            compared.and(!is_nan)
        }
    };
    if number(&b) {
        return add(compared, isnan(a));
    }
    if number(&a) {
        return add(compared, isnan(b));
    }
    // With an `NA` on one side and NaN on the other, AND and OR would lose the `NA`.
    let either_na = a.clone().is_null().or(b.clone().is_null());
    let na = lit(ScalarValue::Boolean(None));
    if_else(either_na, na, add(add(compared, isnan(a)), isnan(b)))
}

fn typed(ty: &HailType, value: i32) -> DfExpr {
    match ty {
        HailType::Int64 => lit(i64::from(value)),
        _ => lit(value),
    }
}

/// The only argument. The signature has already fixed the number of arguments.
fn unary(args: Vec<DfExpr>) -> DfExpr {
    let [a] = <[DfExpr; 1]>::try_from(args).expect("one argument");
    a
}

fn binary(args: Vec<DfExpr>, build: impl FnOnce(DfExpr, DfExpr) -> DfExpr) -> DfExpr {
    let [a, b] = <[DfExpr; 2]>::try_from(args).expect("two arguments");
    build(a, b)
}
