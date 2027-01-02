//! The frame IR: dimensions, frames, the index statement, the dimension constructors, and their
//! typing rules.
//!
//! A frame is a set of dimensions and the fields that span exactly those dimensions. A field has a
//! value at every combination of coordinates, which may be `NA`. Everything here type-checks what it
//! builds, so a [`Frame`] is always well typed. What a frame means is what
//! [`model`](crate::model) evaluates it to.
//!
//! The ideas are on `docs/topics/frames.html`, the text on `docs/topics/notation.html`, and the decisions on
//! `docs/topics/why-frames.html`.
//!
//! The contract:
//!
//! - A line of a statement means the same whatever other lines are there.
//! - How a scheduled frame is lowered can be told from the frame and the headers of those it reads. This is a
//!   rule for whoever changes the IR.
//! - Every node can be restated as statements about single fields over the same dimensions, index fields and
//!   weights. So the frame IR holds no concept that a graph of fields would lack.
//! - Every pass before `lower` takes frames and returns frames, and its output evaluates to the same result as
//!   its input. None applies a set of rules to a fixed point.
//! - The statement and the constructors are public and can be matched on, because `restrict`, `schedule`, `lower`
//!   and `model` each handle every form.
//!
//! Unscheduled frames are here, and scheduled ones in the child `scheduled`. An [`Action`] prints as text
//! that [`Action::parse`] reads back, and a [`ScheduledAction`] as text that [`ScheduledAction::parse`] does.
//!
//! A field of calls can say which dimension their numbers are coordinates of, which is in `held`.
//!
//! Not built yet: a constructor under a parent, such as a filter of the elements within each row; the pairs of
//! a header as one dimension; scans; Join, Unnest, Concat and Range; a Lookup of a key that repeats, or of a prefix
//! of a key; a Group of a frame over several dimensions; a statement or a constructor over the points of a
//! continuous dimension, but to read it through an index field, or to reduce or group it; a measure other than
//! base pairs, or next to another number; asking whether an index field is `NA`; sorting in descending order, or
//! by fields that do not become the key.

mod cells;
mod grids;
mod header;
mod held;
mod parse;
mod parse_scheduled;
mod print;
mod print_scheduled;
mod reads;
mod scheduled;
mod statement;

use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock};

pub(crate) use cells::{
    Cell, NO_BLOCKS, NO_RAGGED, Place, Rewrite, rebuild, rebuild_line, rebuild_lines, rebuild_made,
};
pub use grids::{BLOCK, Grid, NUMBER};
pub use parse_scheduled::StoredFrame;
pub use scheduled::{
    Cuts, Lookup, Places, ReadPart, ReadStrips, Scheduled, ScheduledAction, ScheduledBody,
    ScheduledField, ScheduledInput, ScheduledKind, ScheduledOutput, ScheduledStatement,
    ScheduledSubscript, Target, Tiles, TopLevel,
};
pub use statement::{Body, Clause, Input, Line, Loop, Measure, Output, Statement, Subscript, Term};

pub(crate) use header::{Header, Parents};
pub(crate) use held::Held;

use crate::aggregators::AggError;
use crate::expr::{Env, Expr, FieldRef, TypeError, TypedExpr, check};
use crate::types::{HailType, Name};

pub use crate::text::ParseError;

/// An ordered list of coordinates. Its label is for printing, and two different dimensions can have
/// the same one.
///
/// A ragged one has a list for each combination of coordinates of its parents, as the elements of an array
/// have for each row. Its coordinates mean something only with those of its parents.
///
/// Every call of a dimension constructor makes a new dimension, so two are equal if they come from
/// the same call. A dimension of a stored dataset is the same whenever that dataset is read, and a
/// continuous one is the same wherever its domain is, unless it is the places in the blocks of a grid. The
/// strips that a dataset is stored in, and the places in them, are named by the dataset and its version. Its rows
/// and its genome are cut into the same strips by two grids, so the strips are one dimension and the places two.
/// A pass that rewrites a constructor without changing its coordinates keeps the dimension.
///
/// Coordinates that share a key are ties, told apart only by their order. The keys are those that have at least
/// one coordinate, so a key is gone when a filter drops all of its coordinates.
#[derive(Clone, Debug)]
pub struct Dimension(Arc<DimensionNode>);

#[derive(Debug)]
struct DimensionNode {
    label: Name,
    kind: DimensionKind,
    /// Its parents, which only a ragged one has.
    header: Header,
    /// For a stored dimension, its dataset and its name there.
    stored: Option<(SourceId, Name)>,
    /// For the places in blocks, how the dimension is cut.
    grid: Option<Grid>,
    /// For blocks, whether they are cut as the rows arrive.
    counted: bool,
}

impl DimensionNode {
    fn new(label: Name, kind: DimensionKind) -> DimensionNode {
        DimensionNode {
            label,
            kind,
            header: Header::default(),
            stored: None,
            grid: None,
            counted: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DimensionKind {
    Discrete {
        key: Key,
        /// Whether coordinates may share a key.
        ties: bool,
    },
    /// Every point of a domain. They are not listed anywhere, and are their own key.
    Continuous { domain: Domain },
}

/// The points of a continuous dimension: the loci of one contig, which are the integers from 1 to its
/// length.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Domain {
    pub contig: Name,
    pub length: i32,
}

/// What the key of a continuous dimension is called.
static LOCUS: LazyLock<[Name; 1]> = LazyLock::new(|| ["locus".into()]);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    /// Coordinates are told apart by their order only.
    None,
    /// The coordinates are sorted by these fields.
    Fields(Vec<Name>),
    /// A range of integers, as in a plain matrix.
    Range,
}

/// A stored dataset. A dataset that was rewritten is another version.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceId {
    pub path: Name,
    pub version: Name,
}

impl Dimension {
    /// A dimension of a stored dataset, by the name the dataset gives it.
    pub fn read(source: &SourceId, name: &str, kind: DimensionKind) -> Dimension {
        Dimension(Arc::new(DimensionNode {
            stored: Some((source.clone(), name.into())),
            ..DimensionNode::new(name.into(), kind)
        }))
    }

    /// The same for a ragged dimension, with its parents. Each has the name that the dataset gives it.
    pub fn read_under(
        source: &SourceId,
        name: &str,
        kind: DimensionKind,
        parents: BTreeMap<Name, Dimension>,
    ) -> Result<Dimension, FrameError> {
        Ok(Dimension(Arc::new(DimensionNode {
            stored: Some((source.clone(), name.into())),
            header: Header::direct(parents)?,
            ..DimensionNode::new(name.into(), kind)
        })))
    }

    /// The dimension that has every point of a domain.
    pub fn continuous(label: &str, domain: Domain) -> Dimension {
        Dimension::new(label.into(), DimensionKind::Continuous { domain })
    }

    /// A new dimension, equal to no other unless it is continuous.
    fn new(label: Name, kind: DimensionKind) -> Dimension {
        Dimension(Arc::new(DimensionNode::new(label, kind)))
    }

    /// The same dimension of a stored dataset, with another label.
    fn labelled(&self, label: &Name) -> Dimension {
        Dimension(Arc::new(DimensionNode {
            label: label.clone(),
            kind: self.0.kind.clone(),
            header: self.0.header.clone(),
            stored: self.0.stored.clone(),
            grid: self.0.grid.clone(),
            counted: self.0.counted,
        }))
    }

    pub fn label(&self) -> &Name {
        &self.0.label
    }

    pub fn kind(&self) -> &DimensionKind {
        &self.0.kind
    }

    /// What a ragged dimension has a list of coordinates for each combination of, by the name it has for
    /// each. There are none for any other.
    pub fn parents(&self) -> &BTreeMap<Name, Dimension> {
        &self.0.header.roles
    }

    pub fn is_ragged(&self) -> bool {
        !self.parents().is_empty()
    }

    pub(crate) fn header(&self) -> &Header {
        &self.0.header
    }

    /// The dataset that stores the dimension and its name there, unless it was constructed.
    pub fn stored(&self) -> Option<&(SourceId, Name)> {
        self.0.stored.as_ref()
    }

    pub fn domain(&self) -> Option<&Domain> {
        match self.kind() {
            DimensionKind::Continuous { domain } => Some(domain),
            DimensionKind::Discrete { .. } => None,
        }
    }

    /// The domain, if it is all there is to the dimension.
    fn whole_domain(&self) -> Option<&Domain> {
        self.domain().filter(|_| self.0.grid.is_none())
    }
}

impl PartialEq for Dimension {
    fn eq(&self, other: &Dimension) -> bool {
        let stored = self.0.stored.is_some() && self.0.stored == other.0.stored;
        let domain = self.whole_domain().is_some() && self.whole_domain() == other.whole_domain();
        stored || domain || Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Dimension {}

impl Hash for Dimension {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match (&self.0.stored, self.whole_domain()) {
            (_, Some(domain)) => domain.hash(state),
            (Some(stored), _) => stored.hash(state),
            (None, None) => Arc::as_ptr(&self.0).hash(state),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldType {
    Value(HailType),
    /// The values are coordinates of another dimension.
    Index(IndexType),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexType {
    pub into: Dimension,
    /// No two coordinates point to the same place.
    pub one_to_one: bool,
    /// Every place is pointed to.
    pub onto: bool,
    /// A later coordinate never points to an earlier place.
    pub keeps_order: bool,
    /// Every coordinate points somewhere.
    pub never_na: bool,
}

/// One logical relation: roles, each naming a dimension, and fields that span all of them.
///
/// Two frames are equal if they are the same node.
#[derive(Clone)]
pub struct Frame(Arc<FrameNode>);

struct FrameNode {
    header: Header,
    fields: Vec<(Name, FieldType)>,
    /// The fields made here whose calls hold coordinates.
    held: BTreeMap<Name, Held>,
    kind: FrameKind,
}

/// How a frame is made.
#[derive(Debug)]
pub enum FrameKind {
    /// A frame of a stored dataset, by the name the dataset gives it.
    Read {
        source: SourceId,
        name: Name,
        /// The fields whose calls hold coordinates, each with a stored frame that lists them.
        calls: Vec<(Name, Frame)>,
    },
    /// The key of a continuous dimension.
    Points,
    Index(Statement),
    /// The fields of `of` where `keep` is true, and `index`, an index field into its dimension.
    Filter {
        of: Frame,
        keep: TypedExpr,
        index: Name,
    },
    /// The fields of `of` in the order of some of them, and `index`, an index field into its
    /// dimension.
    Sort {
        of: Frame,
        by: Vec<Name>,
        index: Name,
    },
    /// Some fields of `of`, once for each combination of values they have. They are the key.
    Group {
        of: Frame,
        by: Vec<Name>,
    },
    /// The elements of the array or call `field`, which are a ragged dimension under every role of `of`.
    Elements {
        of: Frame,
        field: Name,
    },
    /// The fields of `of` over the dimension it has, and `index`, an index field to where the key of
    /// `into` has the values of the fields `at`. If it is by number, `index` is a call that holds coordinates.
    Lookup {
        of: Frame,
        at: Vec<Name>,
        into: Frame,
        index: Name,
        matches: Match,
    },
    /// The blocks that the dimension of `of` is cut into, with no fields. Only the meaning of a scheduled
    /// frame has one.
    Blocks {
        of: Frame,
    },
    /// The fields of `of` over the dimension it has, and `index`, an index field to its block in `into`.
    BlockOf {
        of: Frame,
        into: Frame,
        index: Name,
    },
}

/// Which key a Lookup finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    /// The one with equal values. There may be none, and there is none if a value is `NA`.
    Equal,
    /// The group that has these values, `NA` included. There is always one.
    Group,
    /// The interval that contains the value. The key is where each starts, which is in it, and where it ends,
    /// which is not. No two overlap, which a run checks.
    Contains,
    /// The coordinates that the numbers in a call count to. There is one for each, which a run checks.
    Number,
}

/// The fields of the elements of an array: each one, and its position from 0.
pub const ELEMENT: &str = "elem";
pub const POSITION: &str = "pos";

/// The name a dimension constructor's expressions have for the frame it is given.
pub const THIS: &str = "this";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error(transparent)]
    Type(#[from] TypeError),
    #[error(transparent)]
    Aggregator(#[from] AggError),
    #[error("the name {0} is used twice")]
    RepeatedName(Name),
    #[error("{0} holds coordinates, which no aggregator combines")]
    CoordinatesCombined(Name),
    #[error("{0} is not one value where nothing is stored")]
    NoFill(Name),
    #[error("{0} is an index field, which can only be a subscript")]
    IndexFieldAsValue(FieldRef),
    #[error("{0} is not an index field, so it cannot be a subscript")]
    NotAnIndexField(FieldRef),
    #[error("no index variable is called {0}")]
    UnknownVariable(Name),
    #[error("no input is called {0}")]
    UnknownInput(Name),
    #[error("input {input} has no role {role}")]
    UnknownRole { input: Name, role: Name },
    #[error("input {input} has no subscript for its role {role}")]
    MissingSubscript { input: Name, role: Name },
    #[error(
        "{subscript} is over a dimension labelled {found}, and role {role} is over another, labelled {expected}"
    )]
    WrongDimension {
        subscript: String,
        role: Name,
        expected: Name,
        found: Name,
    },
    #[error(
        "{subscript} is under {found}, and the role {role} of input {input} is under {expected} here"
    )]
    WrongParent {
        subscript: String,
        input: Name,
        role: Name,
        expected: String,
        found: String,
    },
    #[error("the variable {var} is under {parent}, so it has to come after it")]
    BeforeItsParent { var: Name, parent: Name },
    #[error("{kept} is kept, and the {parent} that it is under is not")]
    ParentNotKept { kept: Name, parent: Name },
    #[error("the role {role} needs the {parent} that it is under, at one role of the frame")]
    NoParent { role: Name, parent: Name },
    #[error("{0} is not an array or a call, so it has no elements")]
    NotAnArray(Name),
    #[error("{0} does not say what its numbers count, so its elements are nowhere")]
    CountsNothing(Name),
    #[error("{0} is not a call, and looking up the numbers in anything else is not built yet")]
    NotACall(Name),
    #[error(
        "{0} does not list what these calls count: it needs one role over a dimension that they are not \
         over, and the others in the same place"
    )]
    NotOneToCount(String),
    #[error("the numbers in one call count {0}, and in another {1}")]
    CallsDiffer(String, String),
    #[error("a struct that has a call that holds coordinates is not built yet")]
    HeldInStruct,
    #[error("{0} is under a parent, and making another dimension from it is not built yet")]
    UnderAParent(Name),
    #[error("{0}: running a program that has a ragged dimension is not built yet")]
    RaggedNotRun(String),
    #[error("input {0} is subscripted through itself")]
    CircularSubscript(Name),
    #[error("no input is subscripted by the variable {0}, so nothing lists its coordinates")]
    VariableNotRead(Name),
    #[error("no line needs the input {0}")]
    InputNotRead(Name),
    #[error("no line needs a subscript for the role {role} of input {input}")]
    SubscriptNotRead { input: Name, role: Name },
    #[error("the variable {0} is reduced, so the output cannot use it")]
    ReducedVariableWritten(Name),
    #[error("the variable {0} is neither reduced nor used by the output")]
    VariableNotWritten(Name),
    #[error("several values can reach one cell of {0}, so it needs an aggregator")]
    NeedsAggregator(Name),
    #[error("{0} has no aggregator, so it takes one value and no weight")]
    NotOneValue(Name),
    #[error("no aggregator {name} takes ({})", types.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))]
    NoSuchAggregator { name: Name, types: Vec<HailType> },
    #[error(
        "{0} counts one thing at each coordinate, so it has to say what it counts, with `over`"
    )]
    CountsOne(Name),
    #[error("a weight cannot be a {0}")]
    BadWeight(HailType),
    #[error(
        "each field of a statement has a line, and a statement without fields has what lists its coordinates"
    )]
    NoLine,
    #[error("a lookup has a value for each field of the key, and one in intervals has one")]
    WrongNumberOfValues,
    #[error("the lines write to different dimensions")]
    LineDimensionsDiffer,
    #[error(
        "a line of {output} has the types {}, and another has {}",
        types(first),
        types(other)
    )]
    LineTypesDiffer {
        output: Name,
        first: Vec<HailType>,
        other: Vec<HailType>,
    },
    #[error("a dimension is made from a frame over one dimension, and this one has {0}")]
    NotOneDimension(usize),
    #[error("a condition has to be a bool, not {0}")]
    BadCondition(HailType),
    #[error("{0} is a {1}, and a key of that type is not built yet")]
    NotSortable(Name, HailType),
    #[error("{0} does not hold a key of its dimension, so nothing can be looked up in it")]
    NoKey(String),
    #[error("{0} repeats keys, and a lookup in such a frame is not built yet")]
    RepeatedKey(String),
    #[error(
        "what contains a value has a key of two fields of its type, where it starts and ends, and not {} for {}",
        types(key),
        types(found)
    )]
    NotIntervals {
        key: Vec<HailType>,
        found: Vec<HailType>,
    },
    #[error("{} cannot be looked up in a key of {}", types(found), types(key))]
    WrongKey {
        key: Vec<HailType>,
        found: Vec<HailType>,
    },
    #[error("{0} is over the entries of each row, which do not come along through a sort")]
    EntriesDoNotFollow(Name),
    #[error("{0} is not values of the entries, over the columns that the other fields are over")]
    NotEntries(Name),
    #[error("a tile cannot have {0} rows and {1} columns")]
    BadTiles(usize, usize),
    #[error(
        "the boxes of a statement have a size for each variable over blocks, and no other: {0}"
    )]
    BadBoxes(String),
    #[error(
        "rows are left out where a weight lets nothing through, and here they are not all told by one \
         weight along the top-level variables"
    )]
    NoRowsToLeaveOut,
    #[error("a scheduled read is of stored frames, and one was computed")]
    NotStored,
    #[error("a read takes the places of {0} from a small materialized frame, held as lists")]
    NotAValue(Name),
    #[error("{0} is not one of the lists along a dimension that hold its key")]
    NotAKey(FieldRef),
    #[error(
        "the rows along {0} are cut at rising values of the first fields of their key, which are read"
    )]
    BadCuts(Name),
    #[error("what extends {0} has a row for each of its rows, at the same variables")]
    NotItsRows(Name),
    #[error(
        "{0} is numbered in two ways: one input was filtered, and another holds it in lists or \
         numbers it from 0"
    )]
    TwoNumberings(Name),
    #[error("the lists over {0} do not say which coordinates its places have")]
    NotNumbered(Name),
    #[error(
        "the coordinates of {0} are the key of a group, and a field that holds one is not built yet"
    )]
    HoldsAKey(Name),
    #[error("{0} is continuous, and doing something at each of its points is not built yet")]
    AtEachPoint(Name),
    #[error(
        "{0} is continuous, so what reduces it needs a measure of its stretches, as in `weight bp(p)`"
    )]
    NeedsMeasure(Name),
    #[error(
        "only a variable that is reduced over a continuous dimension has a measure, and not {0}"
    )]
    NotMeasured(Name),
    #[error("{0} differs at each point of a stretch, and only a lookup can read it")]
    DiffersAtEachPoint(FieldRef),
    #[error("{0} has a number and a measure as its weight, which is not built yet")]
    TwoWeights(Name),
    #[error("{0} is two nested dimensions of one relation")]
    TwoDimensions(Name),
    #[error("{0} is over the places in a block, and the frame does not have the block outside it")]
    NotInItsBlock(Name),
    #[error("{0} is over the places in a block, and is in two of them at once")]
    TwoBlocks(Name),
    #[error("two variables are over places in the block {0}, which is not built yet")]
    PlacesOfOneBlock(Name),
    #[error(
        "{0} is over the places in each row, and a filter or a sort of blocks is not built yet"
    )]
    BlocksMoved(Name),
    #[error(
        "a result is over {0}, which are blocks that are cut as the rows arrive, so it depends on the run"
    )]
    DependsOnRun(Name),
    #[error("a frame whose rows are filtered needs something over its rows alone")]
    NoRows,
    #[error("a frame with no fields cannot be collected")]
    NoFields,
    #[error("the fields of a collected frame have different nested variables")]
    FieldsDiffer,
}

fn types(types: &[HailType]) -> String {
    let types: Vec<String> = types.iter().map(ToString::to_string).collect();
    format!("({})", types.join(", "))
}

impl Frame {
    /// A frame of a stored dataset. The parent of a ragged role is at the role of its name, or else at the
    /// only one over its dimension.
    pub fn read(
        source: &SourceId,
        name: &str,
        roles: BTreeMap<Name, Dimension>,
        fields: Vec<(Name, HailType)>,
    ) -> Result<Frame, FrameError> {
        Frame::read_calls(source, name, roles, fields, vec![])
    }

    /// The same, where the calls of some fields hold coordinates. Each has a stored frame that lists them, with
    /// one role over a dimension that this frame does not have.
    pub fn read_calls(
        source: &SourceId,
        name: &str,
        roles: BTreeMap<Name, Dimension>,
        fields: Vec<(Name, HailType)>,
        calls: Vec<(Name, Frame)>,
    ) -> Result<Frame, FrameError> {
        let header = Header::direct(roles)?;
        let mut held = BTreeMap::new();
        for (field, lists) in &calls {
            let ty = fields.iter().find(|(name, _)| name == field);
            if !matches!(ty, Some((_, HailType::Call))) {
                return Err(FrameError::NotACall(field.clone()));
            }
            if !matches!(lists.kind(), FrameKind::Read { .. }) {
                return Err(FrameError::NotStored);
            }
            held.insert(field.clone(), lists.counted_from(&header)?);
        }
        let fields = fields
            .into_iter()
            .map(|(field, ty)| (field, FieldType::Value(ty)))
            .collect();
        let kind = FrameKind::Read {
            source: source.clone(),
            name: name.into(),
            calls,
        };
        Frame::holding(header, fields, held, kind)
    }

    /// The frame that has the points of a continuous dimension, as its key. A Lookup in it gives an
    /// index field into the dimension.
    ///
    /// # Panics
    ///
    /// If the dimension is discrete.
    pub fn points(dimension: &Dimension) -> Result<Frame, FrameError> {
        Frame::points_as(dimension.label(), dimension)
    }

    /// The same, under another role.
    fn points_as(role: &Name, dimension: &Dimension) -> Result<Frame, FrameError> {
        assert!(dimension.domain().is_some(), "a continuous dimension");
        let fields = LOCUS.iter().map(|name| {
            let ty = FieldType::Value(HailType::Int32);
            (name.clone(), ty)
        });
        let header = Header::alone(role, dimension.clone());
        Frame::new(header, fields.collect(), FrameKind::Points)
    }

    /// The frame an index statement computes.
    pub fn index(statement: Statement<Expr>) -> Result<Frame, FrameError> {
        let checked = statement::check(statement)?;
        let kind = FrameKind::Index(checked.statement);
        Frame::holding(checked.header, checked.fields, checked.held, kind)
    }

    /// The elements of an array at every combination of this frame's coordinates, over its dimensions and a
    /// new one under all of them, with this label and as its role: each element as [`ELEMENT`], and its
    /// position as [`POSITION`]. An array that is `NA` has none.
    ///
    /// Those of a call that holds coordinates are index fields. They have no position, because the order in a
    /// call has a meaning only if it is phased, and then only together with other calls.
    pub fn elements(&self, field: &str, label: &str) -> Result<Frame, FrameError> {
        for dimension in self.roles().values() {
            if dimension.domain().is_some() {
                return Err(FrameError::AtEachPoint(dimension.label().clone()));
            }
        }
        let position = (POSITION.into(), FieldType::Value(HailType::Int32));
        let fields = match self.field(field) {
            Some(FieldType::Value(HailType::Array(element))) => {
                let element = FieldType::Value(HailType::clone(element));
                vec![(ELEMENT.into(), element), position]
            }
            Some(FieldType::Value(HailType::Call)) => {
                let field = Name::from(field);
                let held = self.held(&field);
                let held = held.ok_or(FrameError::CountsNothing(field))?;
                // Both copies can have one allele, and nobody has to have another.
                let to = IndexType {
                    into: held.into,
                    one_to_one: false,
                    onto: false,
                    keeps_order: false,
                    never_na: true,
                };
                vec![(ELEMENT.into(), FieldType::Index(to))]
            }
            Some(FieldType::Value(_)) => return Err(FrameError::NotAnArray(field.into())),
            Some(FieldType::Index(_)) => {
                return Err(FrameError::IndexFieldAsValue(FieldRef::new(THIS, field)));
            }
            None => return Err(TypeError::UnknownField(FieldRef::new(THIS, field)).into()),
        };
        let mut header = self.0.header.clone();
        let label = Name::from(label);
        let kind = DimensionKind::Discrete {
            key: Key::Range,
            ties: false,
        };
        let new = Dimension(Arc::new(DimensionNode {
            header: header.clone(),
            ..DimensionNode::new(label.clone(), kind)
        }));
        // Each parent is at the role that it has here.
        let own = header.roles.keys().cloned();
        let own: Parents = own.map(|role| (role.clone(), Place::Var(role))).collect();
        if !own.is_empty() {
            header.under.insert(label.clone(), own);
        }
        if header.roles.insert(label.clone(), new).is_some() {
            return Err(FrameError::RepeatedName(label));
        }
        let kind = FrameKind::Elements {
            of: self.clone(),
            field: field.into(),
        };
        Frame::new(header, fields, kind)
    }

    /// The coordinates where `keep` is true, in the same order: this frame's fields there, and an
    /// index field called `index` into the dimension it had. `keep` calls this frame [`THIS`].
    pub fn filter(&self, keep: &Expr, index: &str) -> Result<Frame, FrameError> {
        let old = self.listed()?;
        let new = Dimension::new(old.label().clone(), old.kind().clone());
        self.filter_onto(keep, index, new)
    }

    /// This Filter, made from another frame over the same dimension. It keeps its own dimension, so
    /// `keep` has to be true at the same coordinates as before, which only a pass can promise.
    pub(crate) fn filter_from(&self, of: &Frame, keep: &Expr) -> Result<Frame, FrameError> {
        let FrameKind::Filter { of: old, index, .. } = self.kind() else {
            panic!("only a Filter is made from another frame")
        };
        assert_eq!(old.only_role()?.1, of.only_role()?.1, "the same dimension");
        of.filter_onto(keep, index, self.only_role()?.1.clone())
    }

    fn filter_onto(&self, keep: &Expr, index: &str, new: Dimension) -> Result<Frame, FrameError> {
        let (role, old) = self.only_role()?;
        let mut env = Env::default();
        for (field, ty) in self.fields() {
            if let FieldType::Value(ty) = ty {
                let varies = [role.clone()].into();
                env.bind(FieldRef::new(THIS, field), ty.clone(), varies);
            }
        }
        let keep = check(keep, &env)?;
        held::Numbers::of(&keep, &|field| self.held(&field.field))?;
        if *keep.ty() != HailType::Bool {
            return Err(FrameError::BadCondition(keep.ty().clone()));
        }

        let up = IndexType {
            into: old.clone(),
            one_to_one: true,
            onto: false,
            keeps_order: true,
            never_na: true,
        };
        let mut fields = self.0.fields.clone();
        for (_, ty) in &mut fields {
            // The coordinates that are dropped may be the only ones that pointed somewhere.
            if let FieldType::Index(ty) = ty {
                ty.onto = false;
            }
        }
        fields.push((index.into(), FieldType::Index(up)));
        let kind = FrameKind::Filter {
            of: self.clone(),
            keep,
            index: index.into(),
        };
        Frame::new(Header::alone(role, new), fields, kind)
    }

    /// The same coordinates in the order of some fields, which become the key: this frame's fields
    /// there, and an index field called `index` into the dimension it had. A coordinate where a field
    /// is `NA` is after those where it is not, and ties keep the order they have.
    pub fn sort(&self, by: &[Name], index: &str) -> Result<Frame, FrameError> {
        let old = self.listed()?;
        let kind = DimensionKind::Discrete {
            key: Key::Fields(by.to_vec()),
            ties: true,
        };
        self.sort_onto(by, index, Dimension::new(old.label().clone(), kind))
    }

    /// This Sort, made from another frame over the same dimension. It keeps its own dimension, so
    /// `by` has to have the same values as before.
    pub(crate) fn sort_from(&self, of: &Frame, by: &[Name]) -> Result<Frame, FrameError> {
        let FrameKind::Sort { of: old, index, .. } = self.kind() else {
            panic!("only a Sort is made from another frame")
        };
        assert_eq!(old.only_role()?.1, of.only_role()?.1, "the same dimension");
        of.sort_onto(by, index, self.only_role()?.1.clone())
    }

    fn sort_onto(&self, by: &[Name], index: &str, new: Dimension) -> Result<Frame, FrameError> {
        let (role, old) = self.only_role()?;
        self.key_types(by)?;
        let up = IndexType {
            into: old.clone(),
            one_to_one: true,
            onto: true,
            keeps_order: false,
            never_na: true,
        };
        let mut fields = self.0.fields.clone();
        for (_, ty) in &mut fields {
            if let FieldType::Index(ty) = ty {
                ty.keeps_order = false;
            }
        }
        fields.push((index.into(), FieldType::Index(up)));
        let kind = FrameKind::Sort {
            of: self.clone(),
            by: by.to_vec(),
            index: index.into(),
        };
        Frame::new(Header::alone(role, new), fields, kind)
    }

    /// The type of each of some fields, which have to be ones that a key can have.
    fn key_types(&self, names: &[Name]) -> Result<Vec<HailType>, FrameError> {
        let ty = |name: &Name| {
            let field = FieldRef::new(THIS, name);
            match self.field(name) {
                Some(FieldType::Value(ty)) if ty.is_sortable() => Ok(ty.clone()),
                Some(FieldType::Value(ty)) => {
                    Err(FrameError::NotSortable(name.clone(), ty.clone()))
                }
                Some(FieldType::Index(_)) => Err(FrameError::IndexFieldAsValue(field)),
                None => Err(TypeError::UnknownField(field).into()),
            }
        };
        names.iter().map(ty).collect()
    }

    /// One coordinate for each combination of values that some fields have, in order, with `NA` as a
    /// value that is last. The first frame has those fields, which are its key. The second is this one
    /// with an index field called `index` into the first.
    pub fn group(&self, by: &[Name], index: &str) -> Result<(Frame, Frame), FrameError> {
        let groups = self.groups(by)?;
        let members = self.lookup_matching(by, &groups, index, Match::Group)?;
        Ok((groups, members))
    }

    fn groups(&self, by: &[Name]) -> Result<Frame, FrameError> {
        let kind = DimensionKind::Discrete {
            key: Key::Fields(by.to_vec()),
            ties: false,
        };
        let new = Dimension::new(self.listed()?.label().clone(), kind);
        self.group_onto(by, new)
    }

    /// This Group, made from another frame over the same dimension. It keeps its own dimension, so
    /// its fields have to have the same values as before.
    pub(crate) fn group_from(&self, of: &Frame) -> Result<Frame, FrameError> {
        let FrameKind::Group { by, .. } = self.kind() else {
            panic!("only a Group is made from another frame")
        };
        of.group_onto(by, self.only_role()?.1.clone())
    }

    fn group_onto(&self, by: &[Name], new: Dimension) -> Result<Frame, FrameError> {
        let (role, _) = self.only_role()?;
        let types = self.key_types(by)?.into_iter().map(FieldType::Value);
        let kind = FrameKind::Group {
            of: self.clone(),
            by: by.to_vec(),
        };
        let fields = by.iter().cloned().zip(types).collect();
        Frame::new(Header::alone(role, new), fields, kind)
    }

    /// This frame, with an index field called `index` to where the key of `into` has the values of the
    /// fields `at`. It is `NA` where there is no such key, or one of the values is `NA`.
    pub fn lookup(&self, at: &[Name], into: &Frame, index: &str) -> Result<Frame, FrameError> {
        self.listed()?;
        into.unique_key()?;
        self.lookup_matching(at, into, index, Match::Equal)
    }

    /// This frame, with an index field called `index` to the interval of `into` that contains the value of the
    /// field `at`. It is `NA` where none does, or the value is `NA`. This can be the frame that has the points of a
    /// continuous dimension.
    pub fn lookup_containing(
        &self,
        at: &Name,
        into: &Frame,
        index: &str,
    ) -> Result<Frame, FrameError> {
        into.unique_key()?;
        self.lookup_matching(std::slice::from_ref(at), into, index, Match::Contains)
    }

    /// This frame, with a call called `name` that has the numbers of the call `field`, as coordinates that they
    /// count from 0. `into` lists those: it has one role over a dimension that this frame does not have, and any
    /// other is in the same place as here. A number with no coordinate is an error of the run.
    pub fn lookup_number(
        &self,
        field: &Name,
        into: &Frame,
        name: &str,
    ) -> Result<Frame, FrameError> {
        match self.field(field) {
            Some(FieldType::Value(HailType::Call)) => {}
            Some(_) => return Err(FrameError::NotACall(field.clone())),
            None => return Err(TypeError::UnknownField(FieldRef::new(THIS, field)).into()),
        }
        let held = into.counted_from(self.header())?;
        let mut fields = self.0.fields.clone();
        fields.push((name.into(), FieldType::Value(HailType::Call)));
        let kind = FrameKind::Lookup {
            of: self.clone(),
            at: vec![field.clone()],
            into: into.clone(),
            index: name.into(),
            matches: Match::Number,
        };
        let held = [(name.into(), held)].into();
        Frame::holding(self.0.header.clone(), fields, held, kind)
    }

    fn lookup_matching(
        &self,
        at: &[Name],
        into: &Frame,
        index: &str,
        matches: Match,
    ) -> Result<Frame, FrameError> {
        let (_, own) = self.only_role()?;
        let key = self.key_names();
        // Which of the fields of the key each value is, whatever it is called here.
        let asked: Vec<Option<Name>> = at.iter().map(|name| Cell::key_in(self, name)).collect();
        let is_unique = matches!(
            own.kind(),
            DimensionKind::Discrete {
                key: Key::Fields(_),
                ties: false
            }
        );
        let to = IndexType {
            into: into.only_role()?.1.clone(),
            one_to_one: matches != Match::Contains
                && is_unique
                && key.iter().all(|name| asked.contains(&Some(name.clone()))),
            onto: matches == Match::Group,
            keeps_order: asked.len() <= key.len()
                && asked
                    .iter()
                    .zip(key)
                    .all(|(asked, name)| asked.as_ref() == Some(name)),
            never_na: matches == Match::Group,
        };
        self.lookup_onto(at, into, index, matches, to)
    }

    /// This Lookup, made from other frames over the same dimensions. What it asks for and the key have to
    /// have the same values as before, which only a pass can promise.
    pub(crate) fn lookup_from(
        &self,
        of: &Frame,
        at: &[Name],
        into: &Frame,
    ) -> Result<Frame, FrameError> {
        let FrameKind::Lookup { index, matches, .. } = self.kind() else {
            panic!("only a Lookup is made from other frames")
        };
        let Some(FieldType::Index(to)) = self.field(index) else {
            unreachable!("a Lookup makes an index field")
        };
        assert_eq!(to.into, *into.only_role()?.1, "the same dimension");
        of.lookup_onto(at, into, index, *matches, to.clone())
    }

    fn lookup_onto(
        &self,
        at: &[Name],
        into: &Frame,
        index: &str,
        matches: Match,
        to: IndexType,
    ) -> Result<Frame, FrameError> {
        self.only_role()?;
        let found = self.key_types(at)?;
        let key = into.key_types(into.key_names())?;
        if matches == Match::Contains {
            if found.len() != 1 || key != [found[0].clone(), found[0].clone()] {
                return Err(FrameError::NotIntervals { key, found });
            }
        } else if found != key {
            return Err(FrameError::WrongKey { key, found });
        }
        let mut fields = self.0.fields.clone();
        fields.push((index.into(), FieldType::Index(to)));
        let kind = FrameKind::Lookup {
            of: self.clone(),
            at: at.to_vec(),
            into: into.clone(),
            index: index.into(),
            matches,
        };
        Frame::new(self.0.header.clone(), fields, kind)
    }

    /// The key of a frame that something can be looked up in, with its types.
    pub fn unique_key(&self) -> Result<Vec<(Name, HailType)>, FrameError> {
        self.only_role()?;
        match self.key() {
            None => Err(FrameError::NoKey(self.to_string())),
            Some((_, true)) => Err(FrameError::RepeatedKey(self.to_string())),
            Some((key, false)) => {
                let types = self.key_types(key)?;
                Ok(key.iter().cloned().zip(types).collect())
            }
        }
    }

    /// What the key of the frame's one dimension is called.
    pub(crate) fn key_names(&self) -> &[Name] {
        match self.only_role().map(|(_, dimension)| dimension.kind()) {
            Ok(DimensionKind::Discrete {
                key: Key::Fields(key),
                ..
            }) => key,
            Ok(DimensionKind::Continuous { .. }) => &*LOCUS,
            _ => &[],
        }
    }

    /// The key of the frame's one dimension and whether it repeats, if the frame holds it.
    fn key(&self) -> Option<(&[Name], bool)> {
        let (_, dimension) = self.only_role().ok()?;
        let ties = match dimension.kind() {
            DimensionKind::Discrete {
                key: Key::Fields(_),
                ties,
            } => *ties,
            DimensionKind::Discrete { .. } => return None,
            DimensionKind::Continuous { .. } => false,
        };
        let key = self.key_names();
        let holds = key.iter().all(|name| {
            self.field(name).is_some() && Cell::key_in(self, name).as_ref() == Some(name)
        });
        holds.then_some((key, ties))
    }

    /// The frame that a dimension constructor was given, and what it calls the index field into its
    /// dimension.
    pub fn made_from(&self) -> Option<(&Frame, &Name)> {
        match self.kind() {
            FrameKind::Filter { of, index, .. } | FrameKind::Sort { of, index, .. } => {
                Some((of, index))
            }
            FrameKind::Read { .. }
            | FrameKind::Points
            | FrameKind::Index(_)
            | FrameKind::Group { .. }
            | FrameKind::Elements { .. }
            | FrameKind::Lookup { .. }
            | FrameKind::Blocks { .. }
            | FrameKind::BlockOf { .. } => None,
        }
    }

    /// The frame that a constructor was given. Those that add an index field carry its fields.
    pub(crate) fn given(&self) -> Option<&Frame> {
        match self.kind() {
            FrameKind::Filter { of, .. }
            | FrameKind::Sort { of, .. }
            | FrameKind::Group { of, .. }
            | FrameKind::Elements { of, .. }
            | FrameKind::Lookup { of, .. }
            | FrameKind::Blocks { of }
            | FrameKind::BlockOf { of, .. } => Some(of),
            FrameKind::Read { .. } | FrameKind::Points | FrameKind::Index(_) => None,
        }
    }

    /// The index field that a constructor adds to those it carries.
    pub(crate) fn own_index(&self) -> Option<&Name> {
        match self.kind() {
            FrameKind::Filter { index, .. }
            | FrameKind::Sort { index, .. }
            | FrameKind::Lookup { index, .. }
            | FrameKind::BlockOf { index, .. } => Some(index),
            FrameKind::Read { .. }
            | FrameKind::Points
            | FrameKind::Index(_)
            | FrameKind::Group { .. }
            | FrameKind::Elements { .. }
            | FrameKind::Blocks { .. } => None,
        }
    }

    /// The fields that a constructor reads of the frame it was given: those of a filter's condition,
    /// those that a sort or a group is by, an array, or those that are looked up, where one can be there
    /// twice.
    pub(crate) fn made_by(&self) -> Vec<Name> {
        match self.kind() {
            FrameKind::Filter { keep, .. } => {
                let read = keep.fields_read().into_iter();
                read.map(|field| field.field).collect()
            }
            FrameKind::Sort { by, .. } | FrameKind::Group { by, .. } => by.clone(),
            FrameKind::Elements { field, .. } => vec![field.clone()],
            FrameKind::Lookup { at, .. } => at.clone(),
            FrameKind::Read { .. }
            | FrameKind::Points
            | FrameKind::Index(_)
            | FrameKind::Blocks { .. }
            | FrameKind::BlockOf { .. } => vec![],
        }
    }

    /// The dimension of a frame that has one, whose coordinates are listed.
    fn listed(&self) -> Result<&Dimension, FrameError> {
        if let Some(ragged) = self.ragged() {
            return Err(FrameError::UnderAParent(ragged.label().clone()));
        }
        let (_, dimension) = self.only_role()?;
        match dimension.domain() {
            Some(_) => Err(FrameError::AtEachPoint(dimension.label().clone())),
            None => Ok(dimension),
        }
    }

    /// A ragged dimension of the frame, if it has one.
    pub(crate) fn ragged(&self) -> Option<&Dimension> {
        self.roles().values().find(|over| over.is_ragged())
    }

    /// The role and dimension of a frame that has one.
    pub fn only_role(&self) -> Result<(&Name, &Dimension), FrameError> {
        let mut roles = self.roles().iter();
        match (roles.next(), roles.next()) {
            (Some(only), None) => Ok(only),
            _ => Err(FrameError::NotOneDimension(self.roles().len())),
        }
    }

    fn new(
        header: Header,
        fields: Vec<(Name, FieldType)>,
        kind: FrameKind,
    ) -> Result<Frame, FrameError> {
        Frame::holding(header, fields, BTreeMap::new(), kind)
    }

    fn holding(
        header: Header,
        fields: Vec<(Name, FieldType)>,
        held: BTreeMap<Name, Held>,
        kind: FrameKind,
    ) -> Result<Frame, FrameError> {
        for (i, (name, _)) in fields.iter().enumerate() {
            if fields[..i].iter().any(|(other, _)| other == name) {
                return Err(FrameError::RepeatedName(name.clone()));
            }
        }
        Ok(Frame(Arc::new(FrameNode {
            header,
            fields,
            held,
            kind,
        })))
    }

    /// The dimensions the frame spans, by role. Nothing depends on an order of roles.
    pub fn roles(&self) -> &BTreeMap<Name, Dimension> {
        &self.0.header.roles
    }

    pub(crate) fn header(&self) -> &Header {
        &self.0.header
    }

    pub fn fields(&self) -> impl Iterator<Item = (&Name, &FieldType)> {
        self.0.fields.iter().map(|(name, ty)| (name, ty))
    }

    pub fn field(&self, name: &str) -> Option<&FieldType> {
        self.fields()
            .find(|(other, _)| other.as_ref() == name)
            .map(|(_, ty)| ty)
    }

    pub fn kind(&self) -> &FrameKind {
        &self.0.kind
    }

    /// The frames this one is made from.
    pub fn inputs(&self) -> Vec<&Frame> {
        match self.kind() {
            FrameKind::Read { calls, .. } => calls.iter().map(|(_, lists)| lists).collect(),
            FrameKind::Points => vec![],
            FrameKind::Index(statement) => {
                let inputs = statement.loops().flat_map(|over| &over.inputs);
                inputs.map(|input| &input.frame).collect()
            }
            FrameKind::Filter { of, .. }
            | FrameKind::Sort { of, .. }
            | FrameKind::Group { of, .. }
            | FrameKind::Elements { of, .. }
            | FrameKind::Blocks { of } => vec![of],
            FrameKind::Lookup { of, into, .. } | FrameKind::BlockOf { of, into, .. } => {
                vec![of, into]
            }
        }
    }
}

impl PartialEq for Frame {
    fn eq(&self, other: &Frame) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Frame {}

impl Hash for Frame {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

/// What a program asks for.
#[derive(Clone, Debug)]
pub enum Action {
    /// Return every field of a frame.
    Collect(Frame),
}

impl Action {
    /// A frame that has a ragged dimension, the elements of an array, or calls that hold coordinates.
    pub(crate) fn ragged(&self) -> Option<&Frame> {
        let is_ragged = |frame: &&Frame| {
            let has_elements = matches!(frame.kind(), FrameKind::Elements { .. });
            has_elements || frame.ragged().is_some() || !frame.0.held.is_empty()
        };
        self.frames().into_iter().find(is_ragged)
    }

    /// Every frame the action needs, each once, and after the frames it is made from.
    pub fn frames(&self) -> Vec<&Frame> {
        fn visit<'a>(frame: &'a Frame, frames: &mut Vec<&'a Frame>) {
            if !frames.contains(&frame) {
                for input in frame.inputs() {
                    visit(input, frames);
                }
                frames.push(frame);
            }
        }
        let Action::Collect(frame) = self;
        let mut frames = Vec::new();
        visit(frame, &mut frames);
        frames
    }
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}
