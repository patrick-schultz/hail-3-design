//! The leaf aggregators.

use std::mem::take;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Float64Array, Int64Array};
use arrow::compute::cast;
use arrow::datatypes::{DataType, Float64Type, Int64Type};

use super::weights::{integers, reals};
use super::{AggError, AggProperties, AggSignature, Aggregator, GroupedState, Scalars};
use crate::types::{HailType, Value};

const INTEGER: Scalars = Scalars {
    natural: true,
    boolean: false,
    integer: true,
    real: false,
};
const REAL: Scalars = Scalars {
    real: true,
    ..INTEGER
};

/// A leaf whose groups are independent, described by its data and a way to make a state.
#[derive(Debug)]
struct Leaf {
    signature: AggSignature,
    scalars: Scalars,
    skips: Vec<Value>,
    empty: Value,
    state: fn() -> Box<dyn GroupedState>,
}

impl Aggregator for Leaf {
    fn signature(&self) -> &AggSignature {
        &self.signature
    }

    fn properties(&self) -> AggProperties {
        AggProperties {
            commutative: true,
            scalars: self.scalars,
            skips: self.skips.clone(),
        }
    }

    fn state(&self) -> Box<dyn GroupedState> {
        (self.state)()
    }

    fn empty(&self) -> Value {
        self.empty.clone()
    }
}

/// The number of rows.
pub(super) fn count(args: &[HailType]) -> Option<Arc<dyn Aggregator>> {
    args.is_empty().then(|| {
        Arc::new(Leaf {
            signature: AggSignature {
                args: vec![],
                state: vec![HailType::Int64],
                result: HailType::Int64,
            },
            scalars: INTEGER,
            skips: vec![],
            empty: Value::Int64(0),
            state: || Box::<IntegerSum>::default(),
        }) as Arc<dyn Aggregator>
    })
}

/// The sum of the values that are not `NA`: an int64 for integers and a float64 for floats.
pub(super) fn sum(args: &[HailType]) -> Option<Arc<dyn Aggregator>> {
    let [ty] = args else { return None };
    let leaf = |result: HailType, scalars, zero: Value, state| Leaf {
        signature: AggSignature {
            args: args.to_vec(),
            state: vec![result.clone()],
            result,
        },
        scalars,
        skips: vec![Value::NA],
        empty: zero,
        state,
    };
    let leaf = if ty.is_integer() {
        leaf(HailType::Int64, INTEGER, Value::Int64(0), || {
            Box::<IntegerSum>::default()
        })
    } else if ty.is_float() {
        leaf(HailType::Float64, REAL, Value::Float64(0.0), || {
            Box::<RealSum>::default()
        })
    } else {
        return None;
    };
    Some(Arc::new(leaf))
}

/// The mean of the values that are not `NA`, and NaN if there are none.
pub(super) fn mean(args: &[HailType]) -> Option<Arc<dyn Aggregator>> {
    let [ty] = args else { return None };
    ty.is_numeric().then(|| {
        Arc::new(Leaf {
            signature: AggSignature {
                args: args.to_vec(),
                state: vec![HailType::Float64, HailType::Float64],
                result: HailType::Float64,
            },
            scalars: REAL,
            skips: vec![Value::NA],
            empty: Value::Float64(f64::NAN),
            state: || Box::<Mean>::default(),
        }) as Arc<dyn Aggregator>
    })
}

fn column(array: &ArrayRef, ty: &DataType) -> ArrayRef {
    cast(array, ty).expect("the signature only takes types that can be cast")
}

/// The state of `count`, which has no argument, and of `sum` over integers. Both wrap.
#[derive(Default)]
struct IntegerSum(Vec<i64>);

impl GroupedState for IntegerSum {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: &[usize],
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.0.resize(num_groups.max(self.0.len()), 0);
        let weights = integers(weights, INTEGER)?;
        let values = args.first().map(|array| column(array, &DataType::Int64));
        let values = values
            .as_ref()
            .map(|array| array.as_primitive::<Int64Type>());
        for (row, &group) in groups.iter().enumerate() {
            let value = match values {
                Some(values) if values.is_null(row) => continue,
                Some(values) => values.value(row),
                None => 1,
            };
            if let Some(weight) = weights.get(row) {
                self.0[group] = self.0[group].wrapping_add(value.wrapping_mul(weight));
            }
        }
        Ok(())
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: &[usize],
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.update(states, groups, None, num_groups)
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        vec![self.finish(num_groups)]
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        let mut sums = take(&mut self.0);
        sums.resize(num_groups, 0);
        Arc::new(Int64Array::from(sums))
    }
}

#[derive(Default)]
struct RealSum(Vec<f64>);

impl GroupedState for RealSum {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: &[usize],
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.0.resize(num_groups.max(self.0.len()), 0.0);
        let weights = reals(weights, REAL)?;
        let values = column(&args[0], &DataType::Float64);
        let values = values.as_primitive::<Float64Type>();
        for (row, &group) in groups.iter().enumerate() {
            if let (false, Some(weight)) = (values.is_null(row), weights.get(row)) {
                self.0[group] += values.value(row) * weight;
            }
        }
        Ok(())
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: &[usize],
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.update(states, groups, None, num_groups)
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        vec![self.finish(num_groups)]
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        let mut sums = take(&mut self.0);
        sums.resize(num_groups, 0.0);
        Arc::new(Float64Array::from(sums))
    }
}

/// The sum of the values and the sum of their weights.
#[derive(Default)]
struct Mean {
    sum: RealSum,
    weight: RealSum,
}

impl GroupedState for Mean {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: &[usize],
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.sum.update(args, groups, weights, num_groups)?;
        let ones: Float64Array = (0..groups.len())
            .map(|row| args[0].is_valid(row).then_some(1.0))
            .collect();
        let ones: ArrayRef = Arc::new(ones);
        self.weight.update(&[ones], groups, weights, num_groups)
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: &[usize],
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.sum.merge(&states[..1], groups, num_groups)?;
        self.weight.merge(&states[1..], groups, num_groups)
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        vec![self.sum.finish(num_groups), self.weight.finish(num_groups)]
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        let (sums, weights) = (self.sum.finish(num_groups), self.weight.finish(num_groups));
        let sums = sums.as_primitive::<Float64Type>().values();
        let weights = weights.as_primitive::<Float64Type>().values();
        let means = sums.iter().zip(weights).map(|(sum, weight)| sum / weight);
        Arc::new(Float64Array::from_iter_values(means))
    }
}
