//! The frame IR: dimensions, frames, the index statement, the dimension constructors, and their
//! typing rules.
//!
//! A frame is a set of dimensions and the fields that span exactly those dimensions. A field has a
//! value at every combination of coordinates, which may be `NA`. Everything here type-checks what it
//! builds, so a [`Frame`] is always well typed. What a frame means is what
//! [`model`](crate::model) evaluates it to.
//!
//! Unscheduled frames are here, and scheduled ones in the child `scheduled`.
//!
//! Not built yet: scans; every constructor but [`Frame::compact`]; continuous
//! dimensions; asking whether an index field is `NA`.

mod cells;
mod print;
mod scheduled;
mod statement;

use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

pub(crate) use cells::{Cell, Place, Rewrite, rebuild, rebuild_compact};
pub use scheduled::{
    Places, ReadPart, Scheduled, ScheduledAction, ScheduledField, ScheduledInput, ScheduledKind,
    ScheduledOutput, ScheduledStatement, TopLevel,
};
pub use statement::{Body, Branch, Clause, Input, Statement, Subscript, Term};

use crate::aggregators::AggError;
use crate::expr::{Env, Expr, FieldRef, TypeError, TypedExpr, check};
use crate::types::{HailType, Name};

/// An ordered list of coordinates. Its label is for printing, and two different dimensions can have
/// the same one.
///
/// Every call of a dimension constructor makes a new dimension, so two are equal if they come from
/// the same call. A dimension of a stored dataset is the same whenever that dataset is read.
#[derive(Clone, Debug)]
pub struct Dimension(Arc<DimensionNode>);

#[derive(Debug)]
struct DimensionNode {
    label: Name,
    kind: DimensionKind,
    /// For a stored dimension, its dataset and its name there.
    stored: Option<(SourceId, Name)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DimensionKind {
    Discrete {
        key: Key,
        /// Whether coordinates may share a key.
        ties: bool,
    },
}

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
            label: name.into(),
            kind,
            stored: Some((source.clone(), name.into())),
        }))
    }

    /// A new dimension, equal to no other.
    fn new(label: Name, kind: DimensionKind) -> Dimension {
        Dimension(Arc::new(DimensionNode {
            label,
            kind,
            stored: None,
        }))
    }

    pub fn label(&self) -> &Name {
        &self.0.label
    }

    pub fn kind(&self) -> &DimensionKind {
        &self.0.kind
    }

    /// The dataset that stores the dimension and its name there, unless it was constructed.
    pub fn stored(&self) -> Option<&(SourceId, Name)> {
        self.0.stored.as_ref()
    }
}

impl PartialEq for Dimension {
    fn eq(&self, other: &Dimension) -> bool {
        let stored = self.0.stored.is_some() && self.0.stored == other.0.stored;
        stored || Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Dimension {}

impl Hash for Dimension {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &self.0.stored {
            Some(stored) => stored.hash(state),
            None => Arc::as_ptr(&self.0).hash(state),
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
}

/// One logical relation: roles, each naming a dimension, and fields that span all of them.
///
/// Two frames are equal if they are the same node.
#[derive(Clone)]
pub struct Frame(Arc<FrameNode>);

struct FrameNode {
    roles: BTreeMap<Name, Dimension>,
    fields: Vec<(Name, FieldType)>,
    kind: FrameKind,
}

/// How a frame is made.
#[derive(Debug)]
pub enum FrameKind {
    /// A frame of a stored dataset, by the name the dataset gives it.
    Read {
        source: SourceId,
        name: Name,
    },
    Index(Statement),
    /// The fields of `of` where `keep` is true, and `index`, an index field into its dimension.
    Compact {
        of: Frame,
        keep: TypedExpr,
        index: Name,
    },
}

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
    #[error("input {0} is subscripted through itself")]
    CircularSubscript(Name),
    #[error("no input is subscripted by the variable {0}, so nothing lists its coordinates")]
    VariableNotRead(Name),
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
    #[error("a weight cannot be a {0}")]
    BadWeight(HailType),
    #[error("a statement has at least one branch, and each gives a value for every output")]
    WrongNumberOfValues,
    #[error("the branches write to different dimensions")]
    BranchDimensionsDiffer,
    #[error("the branches give {output} the types {first} and {other}")]
    BranchTypesDiffer {
        output: Name,
        first: HailType,
        other: HailType,
    },
    #[error("a dimension is made from a frame over one dimension, and this one has {0}")]
    NotOneDimension(usize),
    #[error("a condition has to be a bool, not {0}")]
    BadCondition(HailType),
    #[error("a scheduled read is of stored frames, and one was computed")]
    NotStored,
    #[error("a read takes the places of {0} from a small materialized frame, held as lists")]
    NotAValue(Name),
    #[error("what extends {0} has a row for each of its rows, at the same variables")]
    NotItsRows(Name),
    #[error(
        "{0} is numbered in two ways: one input was filtered, and another holds it in lists or \
         numbers it from 0"
    )]
    TwoNumberings(Name),
    #[error("a frame whose rows are filtered needs something over its rows alone")]
    NoRows,
    #[error("a frame with no fields cannot be collected")]
    NoFields,
    #[error("the fields of a collected frame have different nested variables")]
    FieldsDiffer,
}

impl Frame {
    /// A frame of a stored dataset.
    pub fn read(
        source: &SourceId,
        name: &str,
        roles: BTreeMap<Name, Dimension>,
        fields: Vec<(Name, HailType)>,
    ) -> Result<Frame, FrameError> {
        let fields = fields
            .into_iter()
            .map(|(field, ty)| (field, FieldType::Value(ty)))
            .collect();
        let kind = FrameKind::Read {
            source: source.clone(),
            name: name.into(),
        };
        Frame::new(roles, fields, kind)
    }

    /// The frame an index statement computes.
    pub fn index(statement: Statement<Expr>) -> Result<Frame, FrameError> {
        let (roles, fields, statement) = statement::check(statement)?;
        Frame::new(roles, fields, FrameKind::Index(statement))
    }

    /// The coordinates where `keep` is true, in the same order: this frame's fields there, and an
    /// index field called `index` into the dimension it had. `keep` calls this frame [`THIS`].
    pub fn compact(&self, keep: &Expr, index: &str) -> Result<Frame, FrameError> {
        let (_, old) = self.only_role()?;
        let new = Dimension::new(old.label().clone(), old.kind().clone());
        self.compact_onto(keep, index, new)
    }

    /// This Compact, made from another frame over the same dimension. It keeps its own dimension, so
    /// `keep` has to be true at the same coordinates as before, which only a pass can promise.
    pub(crate) fn compact_from(&self, of: &Frame, keep: &Expr) -> Result<Frame, FrameError> {
        let FrameKind::Compact { of: old, index, .. } = self.kind() else {
            panic!("only a Compact is made from another frame")
        };
        assert_eq!(old.only_role()?.1, of.only_role()?.1, "the same dimension");
        of.compact_onto(keep, index, self.only_role()?.1.clone())
    }

    fn compact_onto(&self, keep: &Expr, index: &str, new: Dimension) -> Result<Frame, FrameError> {
        let (role, old) = self.only_role()?;
        let mut env = Env::default();
        for (field, ty) in self.fields() {
            if let FieldType::Value(ty) = ty {
                let varies = [role.clone()].into();
                env.bind(FieldRef::new(THIS, field), ty.clone(), varies);
            }
        }
        let keep = check(keep, &env)?;
        if *keep.ty() != HailType::Bool {
            return Err(FrameError::BadCondition(keep.ty().clone()));
        }

        let up = IndexType {
            into: old.clone(),
            one_to_one: true,
            onto: false,
            keeps_order: true,
        };
        let mut fields = self.0.fields.clone();
        for (_, ty) in &mut fields {
            // The coordinates that are dropped may be the only ones that pointed somewhere.
            if let FieldType::Index(ty) = ty {
                ty.onto = false;
            }
        }
        fields.push((index.into(), FieldType::Index(up)));
        let kind = FrameKind::Compact {
            of: self.clone(),
            keep,
            index: index.into(),
        };
        Frame::new([(role.clone(), new)].into(), fields, kind)
    }

    /// The role and dimension of a frame that has one.
    pub fn only_role(&self) -> Result<(&Name, &Dimension), FrameError> {
        let mut roles = self.0.roles.iter();
        match (roles.next(), roles.next()) {
            (Some(only), None) => Ok(only),
            _ => Err(FrameError::NotOneDimension(self.0.roles.len())),
        }
    }

    fn new(
        roles: BTreeMap<Name, Dimension>,
        fields: Vec<(Name, FieldType)>,
        kind: FrameKind,
    ) -> Result<Frame, FrameError> {
        for (i, (name, _)) in fields.iter().enumerate() {
            if fields[..i].iter().any(|(other, _)| other == name) {
                return Err(FrameError::RepeatedName(name.clone()));
            }
        }
        Ok(Frame(Arc::new(FrameNode {
            roles,
            fields,
            kind,
        })))
    }

    /// The dimensions the frame spans, by role. Nothing depends on an order of roles.
    pub fn roles(&self) -> &BTreeMap<Name, Dimension> {
        &self.0.roles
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
            FrameKind::Read { .. } => vec![],
            FrameKind::Index(statement) => statement
                .branches
                .iter()
                .flat_map(|branch| branch.inputs.iter().map(|input| &input.frame))
                .collect(),
            FrameKind::Compact { of, .. } => vec![of],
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
