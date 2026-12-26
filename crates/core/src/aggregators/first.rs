//! `first`, whose result depends on the order of the rows.

use std::mem::take;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, BooleanArray, new_null_array};
use arrow::compute::interleave;

use super::weights::Weights;
use super::{AggError, AggProperties, AggSignature, Aggregator, GroupedState, Groups, Scalars};
use crate::types::{HailType, Value};

/// A second copy of a value changes nothing, so a weight only says whether there is one.
pub(super) const PRESENCE: Scalars = Scalars {
    natural: false,
    boolean: true,
    integer: false,
    real: false,
};

/// The first value that is sent, which can be `NA`, and `NA` if there is none.
pub(super) fn first(args: &[HailType]) -> Option<Arc<dyn Aggregator>> {
    let [ty] = args else { return None };
    Some(Arc::new(First(AggSignature {
        args: args.to_vec(),
        // The value, and whether there is one.
        state: vec![ty.clone(), HailType::Bool],
        result: ty.clone(),
    })))
}

#[derive(Debug)]
struct First(AggSignature);

impl Aggregator for First {
    fn signature(&self) -> &AggSignature {
        &self.0
    }

    fn properties(&self) -> AggProperties {
        AggProperties {
            commutative: false,
            scalars: PRESENCE,
            skips: vec![],
        }
    }

    fn state(&self) -> Box<dyn GroupedState> {
        Box::new(FirstState {
            ty: self.0.result.clone(),
            columns: vec![],
            found: vec![],
        })
    }

    fn empty(&self) -> Value {
        Value::NA
    }
}

/// Whether the weight of a row is neither `NA` nor 0.
pub(super) fn sent(weights: Option<&ArrayRef>) -> Result<impl Fn(usize) -> bool, AggError> {
    let weights = Weights::<f64>::new(weights, PRESENCE)?;
    Ok(move |row: usize| {
        let (kept, factors) = (weights.kept.as_ref(), weights.factors.as_ref());
        kept.is_none_or(|kept| kept.value(row)) && factors.is_none_or(|factors| factors[row] != 0.0)
    })
}

/// Where the value of each group is, in the columns that had one.
struct FirstState {
    ty: HailType,
    columns: Vec<ArrayRef>,
    found: Vec<Option<(usize, usize)>>,
}

impl FirstState {
    /// The values, and the groups that have one. No groups are left.
    fn take(&mut self, num_groups: usize) -> (ArrayRef, BooleanArray) {
        let mut found = take(&mut self.found);
        found.resize(num_groups, None);
        // A group with no value reads the null that is put before the columns.
        let null = new_null_array(&self.ty.arrow(), 1);
        let columns = take(&mut self.columns);
        let columns: Vec<&dyn Array> = [&null]
            .into_iter()
            .chain(&columns)
            .map(AsRef::as_ref)
            .collect();
        let places = found.iter();
        let places = places.map(|at| at.map_or((0, 0), |(column, row)| (column + 1, row)));
        let values = interleave(&columns, &places.collect::<Vec<_>>());
        let has_one = found.iter().map(|at| Some(at.is_some())).collect();
        (values.expect("the columns have one type"), has_one)
    }
}

impl GroupedState for FirstState {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let is_sent = sent(weights)?;
        self.found.resize(num_groups.max(self.found.len()), None);
        let column = self.columns.len();
        let mut is_read = false;
        for (row, &group) in groups.of_each_value().iter().enumerate() {
            if is_sent(row) && self.found[group].is_none() {
                self.found[group] = Some((column, row));
                is_read = true;
            }
        }
        if is_read {
            self.columns.push(Arc::clone(&args[0]));
        }
        Ok(())
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: Groups,
        num_groups: usize,
    ) -> Result<(), AggError> {
        debug_assert!(states[1].as_boolean_opt().is_some());
        self.update(&states[..1], groups, Some(&states[1]), num_groups)
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        let (values, has_one) = self.take(num_groups);
        vec![values, Arc::new(has_one)]
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        self.take(num_groups).0
    }
}
