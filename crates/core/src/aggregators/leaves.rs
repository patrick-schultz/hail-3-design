//! The leaf aggregators.

use std::mem::take;
use std::sync::Arc;

use arrow::array::{ArrayRef, AsArray, Float64Array, PrimitiveArray};
use arrow::buffer::BooleanBuffer;
use arrow::datatypes::{
    ArrowPrimitiveType, DataType, Float32Type, Float64Type, Int32Type, Int64Type,
};

use super::kernels::{Column, Ones, Scaled, add};
use super::weights::{Factor, Weights};
use super::{AggError, AggProperties, AggSignature, Aggregator, GroupedState, Groups, Scalars};
use crate::types::{HailType, Value};

pub(super) const INTEGER: Scalars = Scalars {
    natural: true,
    boolean: false,
    integer: true,
    real: false,
};
pub(super) const REAL: Scalars = Scalars {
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
            state: || Box::<Sums<i64>>::default(),
        }) as Arc<dyn Aggregator>
    })
}

/// The sum of the values that are not `NA`: an int64 for integers and a float64 for floats.
pub(super) fn sum(args: &[HailType]) -> Option<Arc<dyn Aggregator>> {
    let [ty] = args else { return None };
    // Adding 0 to an integer changes nothing. To a float it does: -0.0 + 0.0 is 0.0.
    let no_change = match ty {
        HailType::Int32 => Some(Value::Int32(0)),
        HailType::Int64 => Some(Value::Int64(0)),
        _ => None,
    };
    let leaf = |result: HailType, scalars, zero: Value, state| Leaf {
        signature: AggSignature {
            args: args.to_vec(),
            state: vec![result.clone()],
            result,
        },
        scalars,
        skips: [Value::NA].into_iter().chain(no_change).collect(),
        empty: zero,
        state,
    };
    let leaf = if ty.is_integer() {
        leaf(HailType::Int64, INTEGER, Value::Int64(0), || {
            Box::<Sums<i64>>::default()
        })
    } else if ty.is_float() {
        leaf(HailType::Float64, REAL, Value::Float64(0.0), || {
            Box::<Sums<f64>>::default()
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

/// Sums of one type, one for each group.
trait Sum: Factor {
    type Arrow: ArrowPrimitiveType<Native = Self>;
    /// Which weights the sums accept.
    const SCALARS: Scalars;

    /// Add the values of a column that are kept, each scaled by its factor.
    fn add_column(
        sums: &mut [Self],
        groups: Groups,
        column: &ArrayRef,
        kept: Option<&BooleanBuffer>,
        factors: Option<&[Self]>,
    );
}

impl Sum for i64 {
    type Arrow = Int64Type;
    const SCALARS: Scalars = INTEGER;

    fn add_column(
        sums: &mut [i64],
        groups: Groups,
        column: &ArrayRef,
        kept: Option<&BooleanBuffer>,
        factors: Option<&[i64]>,
    ) {
        match column.data_type() {
            DataType::Int32 => {
                let values = column.as_primitive::<Int32Type>().values();
                add_values(sums, groups, values, i64::from, kept, factors);
            }
            DataType::Int64 => {
                let values = column.as_primitive::<Int64Type>().values();
                add_values(sums, groups, values, |value| value, kept, factors);
            }
            other => unreachable!("the signature takes no {other}"),
        }
    }
}

impl Sum for f64 {
    type Arrow = Float64Type;
    const SCALARS: Scalars = REAL;

    fn add_column(
        sums: &mut [f64],
        groups: Groups,
        column: &ArrayRef,
        kept: Option<&BooleanBuffer>,
        factors: Option<&[f64]>,
    ) {
        match column.data_type() {
            DataType::Int32 => {
                let values = column.as_primitive::<Int32Type>().values();
                add_values(sums, groups, values, f64::from, kept, factors);
            }
            DataType::Int64 => {
                let values = column.as_primitive::<Int64Type>().values();
                add_values(sums, groups, values, f64::integer, kept, factors);
            }
            DataType::Float32 => {
                let values = column.as_primitive::<Float32Type>().values();
                add_values(sums, groups, values, f64::from, kept, factors);
            }
            DataType::Float64 => {
                let values = column.as_primitive::<Float64Type>().values();
                add_values(sums, groups, values, |value| value, kept, factors);
            }
            other => unreachable!("the signature takes no {other}"),
        }
    }
}

fn add_values<S: Sum, T: Copy>(
    sums: &mut [S],
    groups: Groups,
    values: &[T],
    convert: impl Fn(T) -> S + Copy,
    kept: Option<&BooleanBuffer>,
    factors: Option<&[S]>,
) {
    let terms = Column { values, convert };
    match factors {
        None => add(sums, groups, terms, kept),
        Some(weights) => add(sums, groups, Scaled { terms, weights }, kept),
    }
}

/// Add the weights of the rows that are kept, which is their number if there are no factors.
fn add_weights<S: Sum>(
    sums: &mut [S],
    groups: Groups,
    kept: Option<&BooleanBuffer>,
    factors: Option<&[S]>,
) {
    match factors {
        None => add(sums, groups, Ones, kept),
        Some(values) => add_values(sums, groups, values, |weight| weight, kept, None),
    }
}

/// The state of `count`, which has no argument, and of `sum`. Integers wrap.
#[derive(Default)]
struct Sums<S>(Vec<S>);

impl<S: Sum> Sums<S> {
    /// The sums of at least this many groups.
    fn grown(&mut self, num_groups: usize) -> &mut [S] {
        self.0.resize(num_groups.max(self.0.len()), S::ZERO);
        &mut self.0
    }

    fn take(&mut self, num_groups: usize) -> Vec<S> {
        let mut sums = take(&mut self.0);
        sums.resize(num_groups, S::ZERO);
        sums
    }
}

impl<S: Sum> GroupedState for Sums<S> {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let weights = Weights::<S>::new(weights, S::SCALARS)?;
        let factors = weights.factors.as_deref();
        let sums = self.grown(num_groups);
        match args.first() {
            Some(column) => {
                let kept = weights.kept_values(column);
                S::add_column(sums, groups, column, kept.as_ref(), factors);
            }
            None => add_weights(sums, groups, weights.kept.as_ref(), factors),
        }
        Ok(())
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: Groups,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.update(states, groups, None, num_groups)
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        vec![self.finish(num_groups)]
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        Arc::new(PrimitiveArray::<S::Arrow>::from_iter_values(
            self.take(num_groups),
        ))
    }
}

/// The sum of the values and the sum of their weights.
#[derive(Default)]
struct Mean {
    sum: Sums<f64>,
    weight: Sums<f64>,
}

impl GroupedState for Mean {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let weights = Weights::new(weights, REAL)?;
        let factors = weights.factors.as_deref();
        let kept = weights.kept_values(&args[0]);
        let sums = self.sum.grown(num_groups);
        f64::add_column(sums, groups, &args[0], kept.as_ref(), factors);
        add_weights(
            self.weight.grown(num_groups),
            groups,
            kept.as_ref(),
            factors,
        );
        Ok(())
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: Groups,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.sum.merge(&states[..1], groups, num_groups)?;
        self.weight.merge(&states[1..], groups, num_groups)
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        vec![self.sum.finish(num_groups), self.weight.finish(num_groups)]
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        let (sums, weights) = (self.sum.take(num_groups), self.weight.take(num_groups));
        let means = sums.iter().zip(weights).map(|(sum, weight)| sum / weight);
        Arc::new(Float64Array::from_iter_values(means))
    }
}
