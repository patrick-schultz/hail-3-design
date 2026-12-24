//! Reading a column of weights as numbers.

use arrow::array::{Array, ArrayRef, AsArray};
use arrow::datatypes::{DataType, Float64Type, Int64Type, UInt64Type};

use super::{AggError, Scalars, WeightType};

/// The weight of each row, as a number of type `T`.
pub(super) enum Weights<T> {
    One,
    Each(Vec<T>),
}

impl<T: Copy> Weights<T> {
    /// The weight of a row, or `None` if it is 0, which is no update at all.
    pub(super) fn get(&self, row: usize) -> Option<T>
    where
        T: One,
    {
        match self {
            Weights::One => Some(T::ONE),
            Weights::Each(weights) => Some(weights[row]).filter(|weight| !weight.is_zero()),
        }
    }
}

pub(super) trait One {
    const ONE: Self;
    fn is_zero(&self) -> bool;
}

impl One for i64 {
    const ONE: i64 = 1;
    fn is_zero(&self) -> bool {
        *self == 0
    }
}

impl One for f64 {
    const ONE: f64 = 1.0;
    fn is_zero(&self) -> bool {
        *self == 0.0
    }
}

fn weight_type(array: &dyn Array, scalars: Scalars) -> Result<WeightType, AggError> {
    let rejected = || AggError::WeightNotAccepted(array.data_type().clone());
    let weight = match array.data_type() {
        DataType::Boolean => WeightType::Bool,
        DataType::UInt64 => WeightType::Natural,
        DataType::Int64 => WeightType::Integer,
        DataType::Float64 => WeightType::Real,
        _ => return Err(rejected()),
    };
    if scalars.accepts(weight) {
        Ok(weight)
    } else {
        Err(rejected())
    }
}

/// Weights for a state of integers, which wrap as Hail's integers do.
pub(super) fn integers(
    weights: Option<&ArrayRef>,
    scalars: Scalars,
) -> Result<Weights<i64>, AggError> {
    let Some(array) = weights else {
        return Ok(Weights::One);
    };
    Ok(Weights::Each(match weight_type(array, scalars)? {
        WeightType::Bool => array
            .as_boolean()
            .iter()
            .map(|weight| i64::from(weight == Some(true)))
            .collect(),
        WeightType::Natural => array
            .as_primitive::<UInt64Type>()
            .iter()
            .map(|weight| weight.unwrap_or(0).cast_signed())
            .collect(),
        WeightType::Integer => array
            .as_primitive::<Int64Type>()
            .iter()
            .map(|weight| weight.unwrap_or(0))
            .collect(),
        WeightType::Real => return Err(AggError::WeightNotAccepted(DataType::Float64)),
    }))
}

/// Weights for a state of floats.
#[expect(
    clippy::cast_precision_loss,
    reason = "a weight above 2^53 is rounded, as any term of a floating-point sum is"
)]
pub(super) fn reals(
    weights: Option<&ArrayRef>,
    scalars: Scalars,
) -> Result<Weights<f64>, AggError> {
    let Some(array) = weights else {
        return Ok(Weights::One);
    };
    Ok(Weights::Each(match weight_type(array, scalars)? {
        WeightType::Real => array
            .as_primitive::<Float64Type>()
            .iter()
            .map(|weight| weight.unwrap_or(0.0))
            .collect(),
        _ => match integers(weights, scalars)? {
            Weights::One => return Ok(Weights::One),
            Weights::Each(weights) => weights.into_iter().map(|weight| weight as f64).collect(),
        },
    }))
}
