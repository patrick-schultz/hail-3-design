//! Aggregators made from other aggregators, for index variables that are inside values.
//!
//! Every combinator works the same way: it hands the elements of the lists to the inner state, and
//! says which group they belong to with one number for each list.

use std::sync::Arc;

use arrow::array::{ArrayRef, ListArray, UInt64Array, new_empty_array};
use arrow::buffer::OffsetBuffer;
use arrow::compute::take;

use super::{AggError, AggProperties, AggSignature, Aggregator, GroupedState, Groups};
use crate::flat::{Flat, FlatError};
use crate::types::{HailType, Value, list_field};

fn lists(types: &[HailType]) -> Vec<HailType> {
    types.iter().cloned().map(HailType::array).collect()
}

/// `inner` along a list: every argument, and the weight, is a list on each row, and each element is
/// one row to `inner`. On one row all the lists have one length. A list that is `NA` has no
/// elements.
pub fn over(inner: Arc<dyn Aggregator>) -> Arc<dyn Aggregator> {
    let signature = AggSignature {
        args: lists(&inner.signature().args),
        ..inner.signature().clone()
    };
    Arc::new(Over { inner, signature })
}

/// One result of `inner` for each position: the arguments, and the weight, are lists as for
/// [`over`], and element `i` updates result `i`. The result of a group is as long as the longest list
/// that reached that group, and a list that is `NA` updates nothing.
pub fn each(inner: Arc<dyn Aggregator>) -> Arc<dyn Aggregator> {
    let inner_signature = inner.signature();
    let signature = AggSignature {
        args: lists(&inner_signature.args),
        state: lists(&inner_signature.state),
        result: HailType::array(inner_signature.result.clone()),
    };
    Arc::new(Each { inner, signature })
}

impl From<FlatError> for AggError {
    fn from(error: FlatError) -> AggError {
        match error {
            FlatError::NoList => AggError::NoList,
            FlatError::LengthsDiffer(one, other) => AggError::LengthsDiffer(one, other),
        }
    }
}

/// The elements of the arguments and of the weights.
fn flatten(
    args: &[ArrayRef],
    weights: Option<&ArrayRef>,
) -> Result<(Flat, Option<ArrayRef>), AggError> {
    let mut lists = Flat::new(args.iter().chain(weights))?;
    let weights = weights.and_then(|_| lists.elements.pop());
    Ok((lists, weights))
}

#[derive(Debug)]
struct Over {
    inner: Arc<dyn Aggregator>,
    signature: AggSignature,
}

impl Aggregator for Over {
    fn signature(&self) -> &AggSignature {
        &self.signature
    }

    fn properties(&self) -> AggProperties {
        AggProperties {
            skips: vec![Value::NA, Value::Array(vec![])],
            ..self.inner.properties()
        }
    }

    fn state(&self) -> Box<dyn GroupedState> {
        Box::new(OverState(self.inner.state()))
    }

    fn empty(&self) -> Value {
        self.inner.empty()
    }
}

struct OverState(Box<dyn GroupedState>);

impl GroupedState for OverState {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let (lists, weights) = flatten(args, weights)?;
        let groups = Groups::Runs {
            groups: &groups.of_each_value(),
            offsets: &lists.offsets,
        };
        self.0
            .update(&lists.elements, groups, weights.as_ref(), num_groups)
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: Groups,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.0.merge(states, groups, num_groups)
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        self.0.partial(num_groups)
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        self.0.finish(num_groups)
    }

    fn split(&mut self, first: usize) -> Option<Box<dyn GroupedState>> {
        Some(Box::new(OverState(self.0.split(first)?)))
    }
}

#[derive(Debug)]
struct Each {
    inner: Arc<dyn Aggregator>,
    signature: AggSignature,
}

impl Aggregator for Each {
    fn signature(&self) -> &AggSignature {
        &self.signature
    }

    fn properties(&self) -> AggProperties {
        AggProperties {
            // A list of values that `inner` skips still says how long the result is.
            skips: vec![Value::NA, Value::Array(vec![])],
            ..self.inner.properties()
        }
    }

    fn state(&self) -> Box<dyn GroupedState> {
        Box::new(EachState {
            inner: Arc::clone(&self.inner),
            state: self.inner.state(),
            stride: 0,
            lengths: vec![],
        })
    }

    fn empty(&self) -> Value {
        Value::Array(vec![])
    }
}

/// Result `position` of group `g` is group `g * stride + position` of the inner state.
struct EachState {
    inner: Arc<dyn Aggregator>,
    state: Box<dyn GroupedState>,
    /// The longest list any group has seen.
    stride: usize,
    /// For each group, the longest list it has seen.
    lengths: Vec<usize>,
}

impl EachState {
    /// Make room for these lists, and return the inner group of the first element of each. A longer
    /// stride renumbers the inner groups.
    fn grow(
        &mut self,
        lists: &OffsetBuffer<i32>,
        groups: Groups,
        num_groups: usize,
    ) -> Result<Vec<usize>, AggError> {
        let (old, new) = (self.stride, lists.lengths().max().unwrap_or(0));
        if new > old {
            if old > 0 {
                let count = self.lengths.len();
                let states = self.state.partial(count * old);
                self.state = self.inner.state();
                let groups = Groups::Ramps {
                    first: &(0..count).map(|group| group * new).collect::<Vec<_>>(),
                    offsets: &OffsetBuffer::from_repeated_length(old, count),
                };
                self.state.merge(&states, groups, count * new)?;
            }
            self.stride = new;
        }
        self.lengths.resize(num_groups.max(self.lengths.len()), 0);
        let groups = groups.of_each_value();
        for (&group, length) in groups.iter().zip(lists.lengths()) {
            self.lengths[group] = self.lengths[group].max(length);
        }
        Ok(groups.iter().map(|group| group * self.stride).collect())
    }

    /// Pack one row per inner group into one list per group, and forget every group.
    fn pack(&mut self, types: &[HailType], columns: Vec<ArrayRef>) -> Vec<ArrayRef> {
        let lengths = std::mem::take(&mut self.lengths);
        let stride = std::mem::take(&mut self.stride);
        let ragged = lengths.iter().any(|&length| length != stride);
        let kept: Option<UInt64Array> = ragged.then(|| {
            let indices = lengths
                .iter()
                .enumerate()
                .flat_map(|(group, length)| (0..*length).map(move |i| (group * stride + i) as u64));
            UInt64Array::from_iter_values(indices)
        });
        types
            .iter()
            .zip(columns)
            .map(|(ty, column)| {
                let column = match &kept {
                    Some(kept) if kept.is_empty() => new_empty_array(&ty.arrow()),
                    Some(kept) => take(&column, kept, None).expect("every index is in range"),
                    None if stride == 0 => new_empty_array(&ty.arrow()),
                    None => column,
                };
                let offsets = OffsetBuffer::from_lengths(lengths.iter().copied());
                Arc::new(ListArray::new(list_field(ty), offsets, column, None)) as ArrayRef
            })
            .collect()
    }
}

impl GroupedState for EachState {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let (lists, weights) = flatten(args, weights)?;
        let groups = Groups::Ramps {
            first: &self.grow(&lists.offsets, groups, num_groups)?,
            offsets: &lists.offsets,
        };
        let num_groups = self.lengths.len() * self.stride;
        self.state
            .update(&lists.elements, groups, weights.as_ref(), num_groups)
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: Groups,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let (lists, _) = flatten(states, None)?;
        let groups = Groups::Ramps {
            first: &self.grow(&lists.offsets, groups, num_groups)?,
            offsets: &lists.offsets,
        };
        let num_groups = self.lengths.len() * self.stride;
        self.state.merge(&lists.elements, groups, num_groups)
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        self.lengths.resize(num_groups, 0);
        let columns = self.state.partial(num_groups * self.stride);
        let inner = Arc::clone(&self.inner);
        self.pack(&inner.signature().state, columns)
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        self.lengths.resize(num_groups, 0);
        let column = self.state.finish(num_groups * self.stride);
        let result = self.inner.signature().result.clone();
        self.pack(&[result], vec![column]).remove(0)
    }
}
