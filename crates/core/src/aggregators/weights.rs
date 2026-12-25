//! Reading a column of weights as numbers.

use arrow::array::{Array, ArrayRef, ArrowNativeTypeOp, AsArray, BooleanArray};
use arrow::buffer::{BooleanBuffer, NullBuffer, ScalarBuffer};
use arrow::datatypes::{DataType, Float64Type, Int64Type, UInt64Type};

use super::{AggError, Scalars, WeightType};

/// The weights of some rows: which are not 0, and by what they scale.
pub(super) struct Weights<S: ArrowNativeTypeOp> {
    /// The rows whose weight is neither `NA` nor false. A factor can still be 0.
    pub(super) kept: Option<BooleanBuffer>,
    /// The weight of each row, unless they are all 0 or 1.
    pub(super) factors: Option<ScalarBuffer<S>>,
}

/// A weight as a number of the type of a state.
pub(super) trait Factor: ArrowNativeTypeOp {
    fn natural(weight: u64) -> Self;
    fn integer(weight: i64) -> Self;
    /// `None` if the state holds no reals.
    fn real(weights: &ScalarBuffer<f64>) -> Option<ScalarBuffer<Self>>;
}

/// Integers wrap, as Hail's do.
impl Factor for i64 {
    fn natural(weight: u64) -> i64 {
        weight.cast_signed()
    }

    fn integer(weight: i64) -> i64 {
        weight
    }

    fn real(_: &ScalarBuffer<f64>) -> Option<ScalarBuffer<i64>> {
        None
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a weight above 2^53 is rounded, as any term of a floating-point sum is"
)]
impl Factor for f64 {
    fn natural(weight: u64) -> f64 {
        weight as f64
    }

    fn integer(weight: i64) -> f64 {
        weight as f64
    }

    fn real(weights: &ScalarBuffer<f64>) -> Option<ScalarBuffer<f64>> {
        Some(weights.clone())
    }
}

impl<S: Factor> Weights<S> {
    pub(super) fn new(weights: Option<&ArrayRef>, scalars: Scalars) -> Result<Self, AggError> {
        let Some(array) = weights else {
            return Ok(Weights {
                kept: None,
                factors: None,
            });
        };
        let rejected = || AggError::WeightNotAccepted(array.data_type().clone());
        let weight = match array.data_type() {
            DataType::Boolean => WeightType::Bool,
            DataType::UInt64 => WeightType::Natural,
            DataType::Int64 => WeightType::Integer,
            DataType::Float64 => WeightType::Real,
            _ => return Err(rejected()),
        };
        if !scalars.accepts(weight) {
            return Err(rejected());
        }
        let factors = match weight {
            WeightType::Bool => None,
            WeightType::Natural => {
                let weights = array.as_primitive::<UInt64Type>().values();
                Some(weights.iter().map(|&weight| S::natural(weight)).collect())
            }
            WeightType::Integer => {
                let weights = array.as_primitive::<Int64Type>().values();
                Some(weights.iter().map(|&weight| S::integer(weight)).collect())
            }
            WeightType::Real => {
                let weights = array.as_primitive::<Float64Type>().values();
                Some(S::real(weights).ok_or_else(rejected)?)
            }
        };
        let bits = array.as_boolean_opt().map(BooleanArray::values);
        Ok(Weights {
            kept: both(array.nulls(), bits),
            factors,
        })
    }

    /// The rows that are kept and hold a value.
    pub(super) fn kept_values(&self, values: &dyn Array) -> Option<BooleanBuffer> {
        both(values.nulls(), self.kept.as_ref())
    }
}

/// The rows that are not `NA` and that `bits` keeps.
fn both(nulls: Option<&NullBuffer>, bits: Option<&BooleanBuffer>) -> Option<BooleanBuffer> {
    let nulls = nulls.filter(|nulls| nulls.null_count() > 0);
    match (nulls.map(NullBuffer::inner), bits) {
        (Some(nulls), Some(bits)) => Some(nulls & bits),
        (one, other) => one.or(other).cloned(),
    }
}
