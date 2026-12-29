//! `allele_counts`, whose result is a list.

use std::mem::take;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Int64Array, ListArray};
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::{Int32Type, Int64Type};

use super::leaves::INTEGER;
use super::weights::Weights;
use super::{AggError, AggProperties, AggSignature, Aggregator, GroupedState, Groups};
use crate::types::call::alleles;
use crate::types::{HailType, Value, list_field};

/// How often each allele is in the calls that are sent, the reference allele first. The list ends with the last
/// allele that any of them has, so it can be shorter than the alleles of the variant. Hail 2's `call_stats`
/// is given those.
pub(super) fn allele_counts(args: &[HailType]) -> Option<Arc<dyn Aggregator>> {
    let counts = HailType::array(HailType::Int64);
    (args == [HailType::Call]).then(|| {
        Arc::new(AlleleCounts(AggSignature {
            args: args.to_vec(),
            state: vec![counts.clone()],
            result: counts,
        })) as Arc<dyn Aggregator>
    })
}

#[derive(Debug)]
struct AlleleCounts(AggSignature);

impl Aggregator for AlleleCounts {
    fn signature(&self) -> &AggSignature {
        &self.0
    }

    fn properties(&self) -> AggProperties {
        AggProperties {
            commutative: true,
            scalars: INTEGER,
            skips: vec![Value::NA],
        }
    }

    fn state(&self) -> Box<dyn GroupedState> {
        Box::<Counts>::default()
    }

    fn empty(&self) -> Value {
        Value::Array(vec![])
    }
}

/// Almost every variant has two alleles, so those counts are in one place, and the others are apart.
#[derive(Default)]
struct Counts {
    /// The counts of the first two alleles.
    first: Vec<[i64; 2]>,
    /// How many alleles were seen, up to the last one.
    lengths: Vec<u32>,
    /// The counts of the third allele and later, of the groups that have it.
    rest: Vec<Vec<i64>>,
}

impl Counts {
    fn grow(&mut self, num_groups: usize) {
        let num_groups = num_groups.max(self.first.len());
        self.first.resize(num_groups, [0, 0]);
        self.lengths.resize(num_groups, 0);
    }

    #[inline]
    fn add(&mut self, group: usize, allele: u32, count: i64) {
        self.lengths[group] = self.lengths[group].max(allele + 1);
        match self.first[group].get_mut(allele as usize) {
            Some(counted) => *counted = counted.wrapping_add(count),
            None => self.add_later(group, allele as usize - 2, count),
        }
    }

    #[cold]
    fn add_later(&mut self, group: usize, place: usize, count: i64) {
        self.rest.resize(self.first.len(), vec![]);
        let counts = &mut self.rest[group];
        counts.resize(counts.len().max(place + 1), 0);
        counts[place] = counts[place].wrapping_add(count);
    }
}

impl GroupedState for Counts {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.grow(num_groups);
        let weights = Weights::<i64>::new(weights, INTEGER)?;
        let kept = weights.kept_values(&args[0]);
        let calls = args[0].as_primitive::<Int32Type>().values();
        for (row, (&call, &group)) in calls.iter().zip(&*groups.of_each_value()).enumerate() {
            let count = weights.factors.as_ref().map_or(1, |factors| factors[row]);
            if count != 0 && kept.as_ref().is_none_or(|kept| kept.value(row)) {
                alleles(call).for_each(|allele| self.add(group, allele, count));
            }
        }
        Ok(())
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: Groups,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.grow(num_groups);
        let lists = states[0].as_list::<i32>();
        let counts = lists.values().as_primitive::<Int64Type>().values();
        let ends = lists.value_offsets().windows(2);
        for ((row, ends), &group) in ends.enumerate().zip(&*groups.of_each_value()) {
            if lists.is_valid(row) {
                let [start, end] = [ends[0], ends[1]].map(|at| at.cast_unsigned() as usize);
                for (allele, &count) in (0..).zip(&counts[start..end]) {
                    self.add(group, allele, count);
                }
            }
        }
        Ok(())
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        vec![self.finish(num_groups)]
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        self.grow(num_groups);
        let mut of = take(self);
        of.rest.resize(num_groups, vec![]);
        let lengths = of.lengths.iter().map(|length| *length as usize);
        let offsets = OffsetBuffer::from_lengths(lengths.clone());
        let groups = of.first.iter().zip(&of.rest).zip(lengths);
        let counts =
            groups.flat_map(|((first, rest), length)| first.iter().chain(rest).take(length));
        let counts = Int64Array::from_iter_values(counts.copied());
        let list = ListArray::new(
            list_field(&HailType::Int64),
            offsets,
            Arc::new(counts),
            None,
        );
        Arc::new(list)
    }
}
