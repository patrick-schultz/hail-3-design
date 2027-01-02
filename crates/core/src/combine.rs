//! The fill rule: which rows a statement has to visit, when some of what it reads is not stored.
//!
//! A layout can leave a coordinate out, and says what is read there. An input is required if skipping the
//! coordinates that it does not have changes nothing, and optional if they have to be visited too. This module
//! says which, and what the results then read as where nothing is stored. The idea is on
//! `docs/topics/layouts.html`, and [`decide`] is called when a scheduled statement is made.
//!
//! In a plan that is the kind of join. Two required inputs are an inner join, and two optional ones a full outer
//! join. In the text, `else` is on a read of an optional input, and `fill` after an output says what it reads as:
//!
//! ```text
//! z[…] = V.LAD[…][0] / Ref.MIN_DP[…]  fill NA                       both required
//! x[…] = (A.x[…] else 0.0) + (B.x[…] else 0.0)  fill 0.0             both optional
//! out[c] = {pop = C.pop[c], n = (F.n[c] else 0i64)}                  C has every row, so the output has
//! ```
//!
//! # Statements with no aggregator
//!
//! The result reads as what the expression gives on the fills of all its inputs ([`TypedExpr::known`]). It has no
//! fill if that is not one value: the expression raises there, or reads a field that varies there too.
//!
//! A coordinate can be skipped when an input has nothing there if the expression then gives that same fill, whatever
//! the other inputs have. This is what has to be declared about a function to know that:
//!
//! - It is strict in an argument, so `NA` there gives `NA`. Almost every function is, and the exceptions are few:
//!   `coalesce`, `is_defined`, `if`, `&` and `|`, and `lgt_to_gt` in its list of alleles.
//! - A value annihilates it in an argument, as false does `&`: the result is the same whatever the others are, even
//!   `NA`. So 0 does not annihilate `*`, for which the other argument must never be `NA`. Tracking that is not built
//!   (`docs/topics/why-layouts.html#required-fields`).
//!
//! Where nothing is declared the coordinate is taken to matter. That is always correct, and only less sparse. A
//! declaration that is wrong drops values silently.
//!
//! # Statements with an aggregator
//!
//! A coordinate matters to a reduction only if what is sent from there would change a state. It does not if the
//! weight is 0, false or `NA`, or if the value is one that the aggregator skips, as `sum` skips `NA`, and 0 if it is
//! of integers. A weight `p & q` counts nothing where either part counts nothing, so
//! `(V.GQ[v, s] >= 20) & R.keep[v]` needs only the calls there are, although without one it is `NA` or false, which
//! is not one value.
//!
//! The fill is what the aggregator gives for nothing: 0 for `sum`, NaN for `mean`. The result has every row if all
//! the required inputs do. It can have missing rows if one of those has, or if it is written through an index field,
//! since then only the groups that something reached have a row.
//!
//! # Inside a list
//!
//! The same decision holds for a list that has only some places. `lower` has kernels for such a list next to one with
//! every place, and for runs next to those of a small frame. Two lists that each have only some places are not built.
//! The plan for those is to go through the shorter and seek each place in the longer, or to open both and join.
//!
//! Not built yet: updating an aggregator with a fill, scaled by the number of coordinates that were skipped.
//! An input that needs it is optional.

use std::collections::BTreeMap;

use crate::aggregators::Aggregator;
use crate::expr::{FieldRef, TypedExpr, TypedKind};
use crate::layout::Rows;
use crate::types::{Name, Value};

/// An input, with what its layout says.
#[derive(Clone, Debug)]
pub struct Operand<'a> {
    pub input: &'a Name,
    /// Whether it has something at every coordinate.
    pub rows: Rows,
    /// What the fields that can be missing read as. If it has every row there are none.
    pub fills: BTreeMap<Name, Value>,
}

/// What one output gets at each coordinate.
#[derive(Clone, Debug)]
pub struct Sent<'a> {
    pub args: &'a [TypedExpr],
    pub weight: Option<&'a TypedExpr>,
    /// If there is none, the output is the only argument.
    pub aggregator: Option<&'a dyn Aggregator>,
}

/// How an input is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    /// Only the coordinates that it has are visited.
    Required,
    /// The others are visited too, and it is read there as its fill, which is written `else`.
    Optional,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    /// One for each operand.
    pub kinds: Vec<InputKind>,
    /// Whether the outputs have every row.
    pub rows: Rows,
    /// What each output is where nothing was visited. `None` if that is not one value.
    pub fills: Vec<Option<Value>>,
}

/// Decide for a statement with these outputs, which all have an aggregator or none does. If it adds fields to
/// the rows of an input, that is the `base`, and the result has its rows. If the base is then optional, the
/// result has values where the base has no row, so it cannot be the base.
///
/// Visiting what this says to gives the same values as visiting every coordinate. No input is optional that could be
/// required, as far as the declarations tell. If rows can be missing and an output has no fill, the statement cannot
/// be lowered as it is, and whoever makes it has to bring those rows back.
pub fn decide(outputs: &[Sent], operands: &[Operand], base: Option<&Name>) -> Decision {
    let everywhere = |field: &FieldRef| {
        let mut operands = operands.iter();
        let of = operands.find(|operand| *operand.input == field.input)?;
        of.fills.get(&field.field).cloned()
    };
    let fills = outputs.iter().map(|sent| match sent.aggregator {
        Some(aggregator) => Some(aggregator.empty()),
        None => sent.args[0].known(&everywhere),
    });
    let fills: Vec<Option<Value>> = fills.collect();
    let changes_nothing = |known: &dyn Fn(&FieldRef) -> Option<Value>| {
        let mut each = outputs.iter().zip(&fills);
        each.all(|(sent, fill)| sent.changes_nothing(known, fill.as_ref()))
    };
    let is_reduced = outputs.iter().any(|sent| sent.aggregator.is_some());
    let kinds = operands.iter().map(|operand| {
        let is_required = match operand.rows {
            Rows::Every => true,
            // Each row of the base has a value, whether or not another input has something there.
            _ if !is_reduced && base.is_some_and(|base| base != operand.input) => false,
            Rows::Some => changes_nothing(&|field| match field.input == *operand.input {
                true => operand.fills.get(&field.field).cloned(),
                false => None,
            }),
        };
        match is_required {
            true => InputKind::Required,
            false => InputKind::Optional,
        }
    });
    let kinds: Vec<InputKind> = kinds.collect();
    let mut required = operands.iter().zip(&kinds);
    let rows = if let Some(base) = base {
        let mut base = operands.iter().filter(|operand| operand.input == base);
        base.next().map_or(Rows::Every, |base| base.rows)
    } else if kinds.contains(&InputKind::Required) {
        let is_missing = |(of, kind): (&Operand, &InputKind)| {
            *kind == InputKind::Required && of.rows == Rows::Some
        };
        if required.any(is_missing) {
            Rows::Some
        } else {
            Rows::Every
        }
    } else {
        // Then a coordinate that no input has is visited only if something is there.
        if changes_nothing(&everywhere) {
            Rows::Some
        } else {
            Rows::Every
        }
    };
    Decision { kinds, rows, fills }
}

impl Sent<'_> {
    /// Whether a coordinate where only these fields are known can be skipped, whatever the others are there.
    fn changes_nothing(
        &self,
        known: &dyn Fn(&FieldRef) -> Option<Value>,
        fill: Option<&Value>,
    ) -> bool {
        let Some(aggregator) = self.aggregator else {
            return fill.is_some() && self.args[0].known(known).as_ref() == fill;
        };
        if self.weight.is_some_and(|weight| is_nothing(weight, known)) {
            return true;
        }
        let [arg] = self.args else { return false };
        let arg = arg.known(known);
        arg.is_some_and(|arg| aggregator.properties().skips.contains(&arg))
    }
}

/// Whether a weight counts nothing where only these fields are known, whatever the others are there. It need not
/// be one value: `NA & x` is `NA` or false.
fn is_nothing(weight: &TypedExpr, known: &dyn Fn(&FieldRef) -> Option<Value>) -> bool {
    if let Some(value) = weight.known(known) {
        return match value {
            Value::NA | Value::Bool(false) | Value::Int64(0) => true,
            Value::Float64(weight) => weight == 0.0,
            _ => false,
        };
    }
    match weight.kind() {
        TypedKind::Apply(function, args) => match function.name {
            "&" => args.iter().any(|arg| is_nothing(arg, known)),
            "|" => args.iter().all(|arg| is_nothing(arg, known)),
            _ => false,
        },
        _ => false,
    }
}
