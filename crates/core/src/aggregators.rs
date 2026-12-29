//! The leaf aggregators, their declared properties, and the combinators that nest them.
//!
//! An aggregator is a monoid: a state with an identity and an associative merge. Its state holds
//! many groups at once, as DataFusion's `GroupsAccumulator` does, and an update takes one thing
//! more, a weight for each row. A filter is a weight of false or true.
//!
//! The combinators are Rust functions and no form of the IR names one.
//!
//! Not built yet: every leaf but `count`, `sum`, `mean`, `first`, `dot` and `allele_counts`; `by` and `runs`; grouping by a key
//! that is shared by every row; a tile of anything but `first` and `dot`; a
//! column of results with more than 2^31 elements in its lists.

mod alleles;
mod combinators;
mod dot;
mod first;
mod kernels;
mod leaves;
mod tile;
mod weights;

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use arrow::array::ArrayRef;
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::DataType;

pub use combinators::{at, each, over, scatter};
pub use dot::tile_of_dot;
pub use tile::tile_of_first;

use crate::types::{HailType, Value};

pub trait Aggregator: fmt::Debug + Send + Sync {
    fn signature(&self) -> &AggSignature;
    fn properties(&self) -> AggProperties;
    /// A state with no groups.
    fn state(&self) -> Box<dyn GroupedState>;
    /// The result for a group that no row reached. It never depends on the group.
    fn empty(&self) -> Value;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggSignature {
    pub args: Vec<HailType>,
    /// The columns a partial state is sent as.
    pub state: Vec<HailType>,
    pub result: HailType,
}

#[derive(Clone, Debug)]
pub struct AggProperties {
    /// Whether the order of the input can be ignored.
    pub commutative: bool,
    pub scalars: Scalars,
    /// Arguments that change no state, so rows with one of them need not be sent.
    pub skips: Vec<Value>,
}

/// The kinds of weight an aggregator can scale by in one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scalars {
    pub natural: bool,
    /// Whether only zero and non-zero differ, as for `min`.
    pub boolean: bool,
    pub integer: bool,
    pub real: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeightType {
    Bool,
    Natural,
    Integer,
    Real,
}

impl Scalars {
    pub fn accepts(self, weight: WeightType) -> bool {
        match weight {
            // 0 and 1 scale any monoid.
            WeightType::Bool => true,
            WeightType::Natural => self.natural || self.boolean || self.integer || self.real,
            WeightType::Integer => self.integer,
            WeightType::Real => self.real || self.boolean,
        }
    }
}

impl WeightType {
    /// The Arrow type a column of weights has.
    pub fn arrow(self) -> DataType {
        match self {
            WeightType::Bool => DataType::Boolean,
            WeightType::Natural => DataType::UInt64,
            WeightType::Integer => DataType::Int64,
            WeightType::Real => DataType::Float64,
        }
    }
}

/// Which group each value updates. DataFusion gives one number for each value. Values that come from
/// a list need only one for each list, and the loops over them are then vector loops.
#[derive(Clone, Copy, Debug)]
pub enum Groups<'a> {
    /// Value `i` updates group `groups[i]`.
    Explicit(&'a [usize]),
    /// Every value of list `i` updates group `groups[i]`.
    Runs {
        groups: &'a [usize],
        offsets: &'a OffsetBuffer<i32>,
    },
    /// Value `j` of list `i` updates group `first[i] + j`.
    Ramps {
        first: &'a [usize],
        offsets: &'a OffsetBuffer<i32>,
    },
}

impl<'a> Groups<'a> {
    /// The same groups, written out. A state with no loop of its own for lists starts with this.
    pub fn of_each_value(self) -> Cow<'a, [usize]> {
        match self {
            Groups::Explicit(groups) => Cow::Borrowed(groups),
            Groups::Runs { groups, offsets } => {
                let lists = groups.iter().zip(offsets.lengths());
                let groups = lists.flat_map(|(&group, length)| std::iter::repeat_n(group, length));
                Cow::Owned(groups.collect())
            }
            Groups::Ramps { first, offsets } => {
                let lists = first.iter().zip(offsets.lengths());
                Cow::Owned(
                    lists
                        .flat_map(|(&first, length)| first..first + length)
                        .collect(),
                )
            }
        }
    }
}

/// The states of a number of groups, numbered from 0. A group no row has reached is empty.
pub trait GroupedState: Send + Sync {
    /// Update the group of row `i` with row `i` of `args`, scaled by `weights[i]`, or by 1 if there
    /// are no weights. A weight that is `NA` counts as 0. Every group is below `num_groups`.
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError>;

    /// Merge row `i` of a partial state into the group of row `i`.
    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: Groups,
        num_groups: usize,
    ) -> Result<(), AggError>;

    /// The states of groups 0 to `num_groups - 1`, one row for each. No groups are left.
    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef>;

    /// The results of groups 0 to `num_groups - 1`, one row for each. No groups are left.
    fn finish(&mut self, num_groups: usize) -> ArrayRef;

    /// Take out groups 0 to `first - 1` and number the others from 0, if that copies no state.
    fn split(&mut self, _first: usize) -> Option<Box<dyn GroupedState>> {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AggError {
    #[error("the aggregator does not accept weights of type {0}")]
    WeightNotAccepted(DataType),
    #[error("the lists on one row have lengths {0} and {1}")]
    LengthsDiffer(usize, usize),
    #[error("there is no place {place} among {length}")]
    OutOfRange { place: i64, length: i64 },
    #[error("a tile of {0} by {1} got a value for one of {2} by {3}")]
    TilesDiffer(usize, usize, usize, usize),
    /// Arrow counts the elements of a list with an int32.
    #[error("a tile of {0} by {1} has more cells than a list can hold")]
    TileTooLarge(usize, usize),
    /// An aggregator with no arguments, such as `count`, over a list nobody gave.
    #[error("there is no list, so the number of elements is unknown")]
    NoList,
}

type Constructor = fn(&[HailType]) -> Option<Arc<dyn Aggregator>>;

/// Every leaf, by name, with the aggregator it is for given argument types.
pub fn registry() -> &'static [(&'static str, Constructor)] {
    &[
        ("count", leaves::count),
        ("sum", leaves::sum),
        ("mean", leaves::mean),
        ("first", first::first),
        ("dot", dot::dot),
        ("allele_counts", alleles::allele_counts),
    ]
}

pub fn resolve(name: &str, args: &[HailType]) -> Option<Arc<dyn Aggregator>> {
    let (_, constructor) = registry().iter().find(|(other, _)| *other == name)?;
    constructor(args)
}
