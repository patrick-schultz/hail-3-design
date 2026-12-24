//! Aggregators made from other aggregators, for index variables that are inside values.
//!
//! Every combinator works the same way: it computes which group each element belongs to, and hands
//! the flattened elements to the inner state.

use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, ListArray, UInt64Array, new_empty_array};
use arrow::buffer::OffsetBuffer;
use arrow::compute::take;

use super::{AggError, AggProperties, AggSignature, Aggregator, GroupedState};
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

/// The elements of several columns of lists that agree on their lengths.
struct Elements {
    /// For each element, its row and its place in the row's list.
    places: Vec<(usize, usize)>,
    /// For each column, its elements.
    columns: Vec<ArrayRef>,
    longest: usize,
}

fn flatten(columns: &[&ArrayRef]) -> Result<Elements, AggError> {
    let columns: Vec<&ListArray> = columns.iter().map(|column| column.as_list()).collect();
    let first = *columns.first().ok_or(AggError::NoList)?;
    let mut places = Vec::new();
    let mut longest = 0;
    for row in 0..first.len() {
        if columns.iter().any(|column| column.is_null(row)) {
            continue;
        }
        let length = first.value_length(row).cast_unsigned() as usize;
        for column in &columns[1..] {
            let other = column.value_length(row).cast_unsigned() as usize;
            if other != length {
                return Err(AggError::LengthsDiffer(length, other));
            }
        }
        longest = longest.max(length);
        places.extend((0..length).map(|position| (row, position)));
    }
    let columns = columns
        .iter()
        .map(|column| {
            let offsets = column.value_offsets();
            let start = offsets[0].cast_unsigned() as usize;
            let end = offsets[column.len()].cast_unsigned() as usize;
            if end - start == places.len() {
                // Nothing is left out, so the elements are already in a row.
                return column.values().slice(start, places.len());
            }
            let indices = places
                .iter()
                .map(|&(row, position)| (offsets[row].cast_unsigned() as usize + position) as u64);
            take(
                column.values(),
                &UInt64Array::from_iter_values(indices),
                None,
            )
            .expect("every index is inside a list")
        })
        .collect();
    Ok(Elements {
        places,
        columns,
        longest,
    })
}

/// The elements of the arguments and of the weights.
fn flatten_input(
    args: &[ArrayRef],
    weights: Option<&ArrayRef>,
) -> Result<(Elements, Option<ArrayRef>), AggError> {
    let columns: Vec<&ArrayRef> = args.iter().chain(weights).collect();
    let mut elements = flatten(&columns)?;
    let weights = weights.and_then(|_| elements.columns.pop());
    Ok((elements, weights))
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
        groups: &[usize],
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let (elements, weights) = flatten_input(args, weights)?;
        let groups: Vec<usize> = elements
            .places
            .iter()
            .map(|&(row, _)| groups[row])
            .collect();
        self.0
            .update(&elements.columns, &groups, weights.as_ref(), num_groups)
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: &[usize],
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
    /// Make room for these elements. A longer stride renumbers the inner groups.
    fn grow(
        &mut self,
        elements: &Elements,
        groups: &[usize],
        num_groups: usize,
    ) -> Result<(), AggError> {
        let (old, new) = (self.stride, elements.longest);
        if new > old {
            if old > 0 {
                let states = self.state.partial(self.lengths.len() * old);
                let renumbered: Vec<usize> = (0..self.lengths.len() * old)
                    .map(|group| group / old * new + group % old)
                    .collect();
                self.state = self.inner.state();
                self.state
                    .merge(&states, &renumbered, self.lengths.len() * new)?;
            }
            self.stride = new;
        }
        self.lengths.resize(num_groups.max(self.lengths.len()), 0);
        for &(row, position) in &elements.places {
            let length = &mut self.lengths[groups[row]];
            *length = (*length).max(position + 1);
        }
        Ok(())
    }

    fn inner_groups(&self, elements: &Elements, groups: &[usize]) -> Vec<usize> {
        elements
            .places
            .iter()
            .map(|&(row, position)| groups[row] * self.stride + position)
            .collect()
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
        groups: &[usize],
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let (elements, weights) = flatten_input(args, weights)?;
        self.grow(&elements, groups, num_groups)?;
        let groups = self.inner_groups(&elements, groups);
        let num_groups = self.lengths.len() * self.stride;
        self.state
            .update(&elements.columns, &groups, weights.as_ref(), num_groups)
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: &[usize],
        num_groups: usize,
    ) -> Result<(), AggError> {
        let elements = flatten(&states.iter().collect::<Vec<_>>())?;
        self.grow(&elements, groups, num_groups)?;
        let groups = self.inner_groups(&elements, groups);
        let num_groups = self.lengths.len() * self.stride;
        self.state.merge(&elements.columns, &groups, num_groups)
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
