//! Generated expressions that type-check.

use std::sync::LazyLock;

use crate::expr::{Expr, FieldRef};
use crate::functions::{ScalarFunction, registry};
use crate::types::{HailType, Name};

use super::{Choices, values};

/// What a generated expression may do.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub depth: usize,
    /// Whether to use functions that can raise. In most suites they would hide other failures.
    pub may_raise: bool,
}

/// Every function with argument types it takes, for types a dataset is likely to have.
static CALLS: LazyLock<Vec<(&'static ScalarFunction, Vec<HailType>, HailType)>> =
    LazyLock::new(|| {
        let pool = [
            HailType::Bool,
            HailType::Int32,
            HailType::Int64,
            HailType::Float64,
            HailType::Str,
            HailType::Call,
            HailType::array(HailType::Int32),
        ];
        let mut calls = Vec::new();
        for function in registry() {
            let rows: Vec<Vec<HailType>> = match function.strict.len() {
                1 => pool.iter().map(|a| vec![a.clone()]).collect(),
                _ => pool
                    .iter()
                    .flat_map(|a| pool.iter().map(|b| vec![a.clone(), b.clone()]))
                    .collect(),
            };
            for types in rows {
                if let Some(result) = (function.signature)(&types) {
                    calls.push((function, types, result));
                }
            }
        }
        calls
    });

/// An expression of type `ty` that reads any of `fields`.
pub fn expr(
    choices: &mut Choices,
    fields: &[(FieldRef, HailType)],
    ty: &HailType,
    shape: Shape,
) -> Expr {
    let readable: Vec<&FieldRef> = fields
        .iter()
        .filter(|(_, field_ty)| field_ty == ty)
        .map(|(field, _)| field)
        .collect();
    let deeper = Shape {
        depth: shape.depth.saturating_sub(1),
        ..shape
    };
    let form = if shape.depth == 0 {
        0
    } else {
        choices.below(8)
    };
    match form {
        6 => {
            let condition = expr(choices, fields, &HailType::Bool, deeper);
            let then = expr(choices, fields, ty, deeper);
            Expr::if_else(condition, then, expr(choices, fields, ty, deeper))
        }
        7 => {
            let names = [Name::from("a"), Name::from("b")];
            let other = values::hail_type(choices, 0);
            let pair = Expr::Struct(vec![
                (names[0].clone(), expr(choices, fields, ty, deeper)),
                (names[1].clone(), expr(choices, fields, &other, deeper)),
            ]);
            Expr::GetField(pair.into(), names[0].clone())
        }
        2..6 => {
            let calls: Vec<_> = CALLS
                .iter()
                .filter(|(function, _, result)| {
                    result == ty && (shape.may_raise || function.never_raises)
                })
                .collect();
            if let (HailType::Struct(members), true) = (ty, calls.is_empty()) {
                let member = |(name, ty): &(Name, HailType)| {
                    (name.clone(), expr(choices, fields, ty, deeper))
                };
                return Expr::Struct(members.iter().map(member).collect());
            }
            if calls.is_empty() {
                return Expr::Literal(ty.clone(), values::value(choices, ty));
            }
            let (function, types, _) = choices.pick(&calls);
            let args = types
                .iter()
                .map(|ty| expr(choices, fields, ty, deeper))
                .collect();
            Expr::Apply(function.name.into(), args)
        }
        _ if readable.is_empty() || choices.one_in(6) => {
            Expr::Literal(ty.clone(), values::value(choices, ty))
        }
        _ => Expr::Field((*choices.pick(&readable)).clone()),
    }
}
