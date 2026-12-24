//! Generated types, and values of a type.

use crate::types::{HailType, Name, Value};

use super::Choices;

const LEAVES: [HailType; 7] = [
    HailType::Int32,
    HailType::Bool,
    HailType::Int64,
    HailType::Float32,
    HailType::Float64,
    HailType::Str,
    HailType::Call,
];

/// Any type, nested at most `depth` deep.
pub fn hail_type(choices: &mut Choices, depth: usize) -> HailType {
    match choices.below(if depth == 0 { 4 } else { 6 }) {
        0..4 => choices.pick(&LEAVES).clone(),
        4 => HailType::array(hail_type(choices, depth - 1)),
        _ => HailType::Struct(
            (0..choices.below(4))
                .map(|i| (Name::from(format!("f{i}")), hail_type(choices, depth - 1)))
                .collect(),
        ),
    }
}

/// Any value of a type: `NA`, NaN, infinities, negative zero and the ends of the integers included.
pub fn value(choices: &mut Choices, ty: &HailType) -> Value {
    any(choices, ty, false)
}

/// A value whose sums and products are exact: floats are small multiples of 1/4. `NA` is included.
pub fn exact_value(choices: &mut Choices, ty: &HailType) -> Value {
    any(choices, ty, true)
}

fn any(choices: &mut Choices, ty: &HailType, exact: bool) -> Value {
    if choices.one_in(5) {
        return Value::NA;
    }
    match ty {
        HailType::Bool => Value::Bool(choices.below(2) == 1),
        HailType::Int32 if exact => Value::Int32(small(choices)),
        HailType::Int32 => Value::Int32(*choices.pick(&[0, 1, 2, 3, -1, -7, i32::MAX, i32::MIN])),
        HailType::Int64 if exact => Value::Int64(small(choices).into()),
        HailType::Int64 => Value::Int64(*choices.pick(&[0, 1, 2, 3, -1, -7, i64::MAX, i64::MIN])),
        #[expect(clippy::cast_precision_loss, reason = "the integer is small")]
        HailType::Float32 if exact => Value::Float32(small(choices) as f32 / 4.0),
        HailType::Float32 => Value::Float32(*choices.pick(&[
            0.0,
            1.0,
            0.5,
            -2.25,
            -0.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ])),
        HailType::Float64 if exact => Value::Float64(f64::from(small(choices)) / 4.0),
        HailType::Float64 => Value::Float64(*choices.pick(&[
            0.0,
            1.0,
            0.5,
            -2.25,
            -0.0,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ])),
        HailType::Str => Value::Str((*choices.pick(&["", "a", "b", "EUR"])).into()),
        HailType::Call => Value::Call(call(choices)),
        HailType::Array(element) => Value::Array(
            (0..choices.below(4))
                .map(|_| any(choices, element, exact))
                .collect(),
        ),
        HailType::Struct(fields) => Value::Struct(
            fields
                .iter()
                .map(|(_, ty)| any(choices, ty, exact))
                .collect(),
        ),
    }
}

fn small(choices: &mut Choices) -> i32 {
    *choices.pick(&[0, 1, 2, 3, 5, 8, -1, -4])
}

/// A call of ploidy 0, 1 or 2 over a few alleles, packed as Hail 2 packs it.
fn call(choices: &mut Choices) -> i32 {
    let ploidy = 2 - choices.below(3).saturating_sub(choices.below(2) + 1);
    let mut allele = || i32::try_from(choices.below(3)).expect("below 3");
    let (j, k) = (allele(), allele());
    let phased = allele() == 2;
    let pair = |j: i32, k: i32| k * (k + 1) / 2 + j;
    let representation = match (ploidy, phased) {
        (0, _) => 0,
        (1, _) => j,
        (_, true) => pair(j, j + k),
        (_, false) => pair(j.min(k), j.max(k)),
    };
    let ploidy = i32::try_from(ploidy).expect("at most 2");
    representation << 3 | ploidy << 1 | i32::from(phased)
}
