//! Scheduled frames, which say how each statement is run.
//!
//! A scheduled frame is one relation. Its top-level variables, in the first bracket, are columns, and
//! a field can have nested variables, in the second bracket, which are places in the value on a row.
//! So it can hold fields of several unscheduled frames, and each of its fields knows which one it
//! means. Building a scheduled frame builds those too: that is what checks its types, and what
//! [`ScheduledAction::meaning`] gives the model to evaluate.
//!
//! A role over the places in the blocks of a grid is ragged: how many it has depends on the block. A frame
//! says which role that is, and has it outside the ragged one. The two together are one coordinate of the
//! dimension that the grid cuts, which is what they mean. A block without its places means itself, so
//! reducing the places is a reduction through the grid.
//!
//! What a statement makes of rows that are not stored is decided by [`combine`](crate::combine). An input that
//! is read as its fill where it has nothing is [optional](Scheduled::is_optional).
//!
//! Not built yet: `for every`; loop orders; filters, sorts and lookups of blocks; two variables over places in one block; joins
//! through an index field, but for those to a tile; several branches that are not over the same variables;
//! writing through an index field, but to a group; the elements of an array and the ties
//! of a key as ragged roles.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use super::reads::in_order;
use super::{
    Action, BLOCK, Body, Branch, Clause, Dimension, DimensionKind, FieldType, Frame, FrameError,
    FrameKind, Grid, IndexType, Input, Key, SourceId, Statement, Subscript, THIS, Term,
};
use crate::aggregators::{self, Aggregator};
use crate::combine::{Decision, InputKind, Operand, Sent, decide};
use crate::expr::{Env, Expr, FieldRef, TypeError, TypedExpr, check};
use crate::layout::{Coord, Layout, Level, Rows, Stored, StoredField, index_values};
use crate::types::{HailType, Name, Value, key_order, unused_name};

/// One relation. Two are equal if they are the same node.
#[derive(Clone)]
pub struct Scheduled(Arc<Node>);

#[derive(Clone)]
struct Node {
    top: Vec<TopLevel>,
    fields: Vec<ScheduledField>,
    /// For each ragged role, those that its extent depends on.
    ragged: Ragged,
    /// The nested roles whose lists have every place, with the coordinates of those next to them, and how those
    /// are stored.
    numbered: BTreeMap<Name, Coord>,
    kind: ScheduledKind,
    materialized: bool,
    /// How many tasks add up what it reduces, if that is not one for each partition.
    tasks: Option<usize>,
    /// How many blocks of each variable a task has, if it is not the partitions of the input that say.
    boxes: Option<Vec<(Name, usize)>>,
    /// Whether the rows that a weight lets nothing through to are left out.
    leaves_out: bool,
    /// An unscheduled frame over the top-level dimensions, for when no field is one of its own.
    rows: Option<Frame>,
    missing: Missing,
}

/// What of a frame is not stored.
#[derive(Clone, Debug, Default)]
struct Missing {
    /// Whether a row can be missing.
    rows: bool,
    /// The nested roles whose lists have only some places, and how those are stored.
    sparse: BTreeMap<Name, Coord>,
    /// What each field that can be missing reads as.
    fills: BTreeMap<Name, Value>,
    /// The inputs that are read as their fills where they have nothing.
    optional: BTreeSet<Name>,
}

/// Only the places in blocks are ragged in a scheduled frame so far, and no call holds coordinates.
fn not_ragged(frame: &Frame) -> Result<(), FrameError> {
    match frame.ragged().is_some() || !frame.0.held.is_empty() {
        true => Err(FrameError::RaggedNotRun(frame.to_string())),
        false => Ok(()),
    }
}

/// The roles that the extents of others depend on, or the same for variables.
type Ragged = BTreeMap<Name, Vec<Name>>;

/// A top-level variable of a relation, which is a column.
#[derive(Clone, Debug)]
pub struct TopLevel {
    pub role: Name,
    pub dimension: Dimension,
    /// How its coordinates are numbered. A filter keeps the numbers it finds, and lists count from 0.
    pub coord: Coord,
}

#[derive(Clone, Debug)]
pub struct ScheduledField {
    pub name: Name,
    pub ty: FieldType,
    /// The second bracket, outer to inner.
    pub nested: Vec<(Name, Dimension)>,
    pub stored: Stored,
    /// For an index field, how the coordinates it holds are numbered.
    into: Option<Coord>,
    /// The unscheduled frame whose field of this name it is.
    meaning: Frame,
}

#[derive(Clone, Debug)]
pub enum ScheduledKind {
    /// Frames of one stored dataset with the same rows, read together.
    Read {
        parts: Vec<ReadPart>,
        /// The partitions, if they matter. A join needs both sides to have the same.
        cuts: Option<Cuts>,
    },
    /// A frame that is stored in strips.
    Strips(ReadStrips),
    /// The rows where `keep` is true, with every field, and `index`, an index field into the
    /// dimension the rows had. `keep` calls the frame [`THIS`].
    Filter {
        of: Scheduled,
        keep: TypedExpr,
        index: Name,
    },
    /// The rows in the order of some fields, with every field, and `index`, an index field into the
    /// dimension they had. They are numbered from 0.
    Sort {
        of: Scheduled,
        by: Vec<Name>,
        index: Name,
    },
    Tiles(Tiles),
    /// The number of each block of a grid, which is its coordinate. So a statement that has the block reads
    /// it from there, and nothing is joined.
    Blocks(Grid),
    /// The points of a continuous dimension, which are their own key. Nothing lists them, so a statement reads
    /// this only to say what it looks up.
    Points,
    Statement(ScheduledStatement),
}

/// Some entry fields of a relation, stored as tiles before anything reads them. There is a row for each
/// strip and each block of columns, and its values are matrices.
///
/// A strip is the next rows that a partition of `of` has, up to a number. So strips are full whatever a
/// filter dropped, and only the last one of a partition has fewer rows. The tiles of one strip have the
/// same rows, in the same order.
#[derive(Clone, Debug)]
pub struct Tiles {
    pub of: Scheduled,
    pub fields: Vec<Name>,
    /// The most rows of a tile.
    pub rows: usize,
    /// The columns of a tile. The last one of a strip can have fewer.
    pub cols: usize,
}

/// The fields read from one stored frame.
#[derive(Clone, Debug)]
pub struct ReadPart {
    pub frame: Frame,
    pub fields: Vec<Name>,
    /// The roles held as lists, and the places each list has.
    pub nested: Vec<(Name, Places)>,
}

/// Some fields of a frame that is stored in strips. The first column is the strip. The dimension that is cut is
/// the next one, or is in lists of the places in the strip where something is stored. Elsewhere, and where a
/// row is missing, a field reads as its fill.
#[derive(Clone, Debug)]
pub struct ReadStrips {
    pub frame: Frame,
    pub fields: Vec<Name>,
    /// How the whole frame is stored. A coordinate that is a [`Coord::Flat`] or a [`Coord::Run`] is in the
    /// strip.
    pub layout: Layout,
    /// How many coordinates each role has. A continuous dimension has none that are listed.
    pub counts: BTreeMap<Name, usize>,
    /// The first strip of each partition but the first.
    pub cuts: Vec<usize>,
}

/// What a dataset calls the dimension that has its strips.
const STRIPS: &str = "strips of the genome";

impl ReadStrips {
    /// The dimension that has the strips of a dataset. All that it stores in strips is over it.
    fn strips(&self) -> Result<Dimension, FrameError> {
        let kind = DimensionKind::Discrete {
            key: Key::None,
            ties: false,
        };
        let label = self.layout.top.first().ok_or(FrameError::NotStored)?;
        Ok(Dimension::read(self.source()?, STRIPS, kind).labelled(&label.0))
    }

    /// The dimension that has the places in a strip of what a role is over.
    fn places(&self, role: &Name) -> Result<Dimension, FrameError> {
        let grid = Grid::new(&self.frame, role, &self.strips()?)?;
        let name = format!("{} in {STRIPS}", grid.flat().label());
        Ok(Dimension::places(grid, Some((self.source()?, &name))))
    }

    fn source(&self) -> Result<&SourceId, FrameError> {
        match self.frame.kind() {
            FrameKind::Read { source, .. } => Ok(source),
            _ => Err(FrameError::NotStored),
        }
    }

    fn stored(&self, name: &Name) -> Result<&StoredField, FrameError> {
        let mut fields = self.layout.fields.iter();
        let found = fields.find(|field| field.name == *name);
        found.ok_or_else(|| TypeError::UnknownField(FieldRef::new(THIS, name)).into())
    }

    /// What a field reads as where nothing is stored, or `None` if something always is.
    pub fn fill(&self, name: &Name) -> Option<&Value> {
        self.stored(name).ok()?.fill.as_ref()
    }
}

#[derive(Clone, Debug)]
pub enum Places {
    /// Every place of the stored dimension, which has this many.
    Every(usize),
    /// Those in a list of a small frame, an index field into the stored dimension. The stored lists
    /// have `of` places.
    At {
        frame: Scheduled,
        field: Name,
        of: usize,
    },
}

impl Places {
    /// The number of places that a stored list has.
    pub fn stored(&self) -> usize {
        match self {
            Places::Every(count) | Places::At { of: count, .. } => *count,
        }
    }
}

/// Ranges of a key, each with the rows of one partition: those before the first cut, those from each cut
/// up to the next, and those from the last on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cuts {
    /// The first fields of the key, or all of it. Rows that are equal in these are in one partition.
    pub by: Vec<Name>,
    /// A value for each of those fields, in the order of the key.
    pub at: Vec<Vec<Value>>,
}

/// One loop over every combination of its variables. Each output uses some of them as its
/// coordinates and reduces the others, in the order they are listed.
#[derive(Clone, Debug)]
pub struct ScheduledStatement<E = TypedExpr> {
    /// The input whose rows and fields the result keeps, written `F + x`.
    pub extends: Option<Name>,
    pub vars: Vec<(Name, Dimension)>,
    pub inputs: Vec<ScheduledInput>,
    /// The first bracket of every output: a role, and where a value goes along it.
    pub top: Vec<(Name, Target)>,
    pub outputs: Vec<ScheduledOutput<E>>,
}

#[derive(Clone, Debug)]
pub struct ScheduledInput {
    pub name: Name,
    pub frame: Scheduled,
    /// Where each role is read. A field can be used if all its roles are here.
    pub at: BTreeMap<Name, ScheduledSubscript>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduledSubscript {
    Var(Name),
    /// At the coordinates in an index field of another input. For places in a block it can hold coordinates
    /// of the dimension that is cut. They then have to be in the block that the index field was read in,
    /// which whoever writes the statement knows.
    Through(FieldRef),
    /// At the row whose key has some values of other inputs. The key is of this input, whose fields
    /// are `NA` where there is no such row. This is a join.
    Lookup(Lookup),
}

/// Where the values of an output go along a top-level role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Var(Name),
    /// To the row whose key has these values, as a [`Lookup`] reads from one. There is a row for each
    /// combination of values that comes up, with `NA` as a value like any other. The names are those that
    /// the fields of the key have in the result.
    Group(Vec<(Name, FieldRef)>),
    /// To the coordinate that an index field holds, and nowhere where that is `NA`. If no two are the same,
    /// nothing is combined. Otherwise the row of a coordinate that none holds is missing.
    Through(FieldRef),
    /// Out of a block: to the coordinate that a place in it has in the dimension that is cut. The block and the
    /// place are that coordinate, so this means what a `Var` does.
    Flat {
        block: Name,
        place: Name,
    },
}

impl Target {
    pub fn var(&self) -> Option<&Name> {
        match self {
            Target::Var(var) => Some(var),
            Target::Group(_) | Target::Through(_) | Target::Flat { .. } => None,
        }
    }

    /// The variable whose coordinates the rows have, if there is one.
    fn along(&self) -> Option<&Name> {
        match self {
            Target::Var(var) | Target::Flat { place: var, .. } => Some(var),
            Target::Group(_) | Target::Through(_) => None,
        }
    }
}

impl From<Subscript> for ScheduledSubscript {
    fn from(at: Subscript) -> ScheduledSubscript {
        match at {
            Subscript::Var(var) => ScheduledSubscript::Var(var),
            Subscript::Through(index) => ScheduledSubscript::Through(index),
        }
    }
}

impl ScheduledInput {
    /// The variable a role is read at, if it is read at one.
    pub fn var(&self, role: &Name) -> Option<&Name> {
        match self.at.get(role)? {
            ScheduledSubscript::Var(var) => Some(var),
            _ => None,
        }
    }

    /// The Lookup that finds its rows, if one does.
    pub fn lookup(&self) -> Option<&Lookup> {
        self.at.values().find_map(|at| match at {
            ScheduledSubscript::Lookup(lookup) => Some(lookup),
            _ => None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct ScheduledOutput<E = TypedExpr> {
    pub name: Name,
    /// The second bracket: a role, and the variable it is.
    pub nested: Vec<(Name, Name)>,
    pub aggregator: Option<Name>,
    pub body: ScheduledBody<E>,
}

/// What an output holds at each combination of its variables.
#[derive(Clone, Debug)]
pub enum ScheduledBody<E = TypedExpr> {
    Term(Term<E>),
    /// What several branches send to the output, in the order that its aggregator sees them.
    Branches(Vec<Term<E>>),
    /// The output is an index field.
    Index(Subscript),
    /// The output is an index field, to the point of a continuous dimension that a field has the locus of.
    Point(FieldRef, Dimension),
    /// The output is an index field, to where a key has some values.
    Lookup(Lookup),
    /// The output is an index field, to the interval that contains a value. The key is where each starts and where
    /// it ends.
    Interval(Lookup),
}

/// Where the unique key of a dimension has the values of some fields. It is `NA` if there is no such
/// place, or if one of the values is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lookup {
    pub at: Vec<FieldRef>,
    /// The key, in its order. For an output these are lists, of an input that has no subscript for their
    /// role. For a subscript they are fields of the rows it finds.
    pub key: Vec<FieldRef>,
}

impl<E> ScheduledBody<E> {
    /// How many branches send something to the output.
    pub fn branches(&self) -> usize {
        match self {
            ScheduledBody::Branches(terms) => terms.len(),
            _ => 1,
        }
    }

    /// What each branch sends, if it is values.
    pub fn terms(&self) -> &[Term<E>] {
        match self {
            ScheduledBody::Term(term) => std::slice::from_ref(term),
            ScheduledBody::Branches(terms) => terms,
            ScheduledBody::Index(_)
            | ScheduledBody::Point(..)
            | ScheduledBody::Lookup(_)
            | ScheduledBody::Interval(_) => &[],
        }
    }
}

impl<E> From<Body<E>> for ScheduledBody<E> {
    fn from(body: Body<E>) -> ScheduledBody<E> {
        match body {
            Body::Term(term) => ScheduledBody::Term(term),
            Body::Index(at) => ScheduledBody::Index(at),
        }
    }
}

impl ScheduledField {
    /// The type of one value, if the field is not an index field.
    pub fn value_type(&self) -> Option<&HailType> {
        match &self.ty {
            FieldType::Value(ty) => Some(ty),
            FieldType::Index(_) => None,
        }
    }

    fn field_ref(&self, input: &str) -> FieldRef {
        FieldRef::new(input, &self.name)
    }
}

/// The coordinates that a frame has along the first bracket, whatever they are along its other roles.
fn rows_of(frame: &Frame, top: &[TopLevel]) -> Result<Frame, FrameError> {
    let is_top = |role: &Name| top.iter().any(|top| top.role == *role);
    let at = |role: &Name| (role.clone(), Subscript::Var(role.clone()));
    let roles = frame.roles();
    let branch = Branch {
        vars: roles
            .iter()
            .map(|(role, over)| (role.clone(), over.clone()))
            .collect(),
        inputs: vec![Input {
            name: "of".into(),
            frame: frame.clone(),
            at: roles.keys().map(at).collect(),
        }],
        clauses: roles
            .keys()
            .filter(|role| !is_top(role))
            .map(|role| (role.clone(), Clause::Reduce))
            .collect(),
        values: vec![],
        to: roles.keys().filter(|role| is_top(role)).map(at).collect(),
    };
    Frame::index(Statement {
        branches: vec![branch],
        outputs: vec![],
    })
}

impl Scheduled {
    /// Read stored frames that have the same rows, with `top` as their top-level roles.
    pub fn read(top: &[&str], mut parts: Vec<ReadPart>) -> Result<Scheduled, FrameError> {
        // Without a field there is nothing to read along the other roles.
        for part in parts.iter_mut().filter(|part| part.fields.is_empty()) {
            part.nested.clear();
        }
        let first = &parts.first().ok_or(FrameError::NotStored)?.frame;
        let top = top
            .iter()
            .map(|role| {
                let dimension = role_of(first, role)?.clone();
                Ok(TopLevel {
                    role: (*role).into(),
                    dimension,
                    coord: Coord::Position,
                })
            })
            .collect::<Result<Vec<_>, FrameError>>()?;
        let mut fields = Vec::new();
        for part in &parts {
            if !matches!(part.frame.kind(), FrameKind::Read { .. }) {
                return Err(FrameError::NotStored);
            }
            not_ragged(&part.frame)?;
            fields.extend(read_part(&top, part)?);
        }
        let over_rows = |part: &&ReadPart| part.frame.roles().len() == top.len();
        let rows = match parts.iter().find(over_rows) {
            Some(part) => part.frame.clone(),
            None => rows_of(first, &top)?,
        };
        let kind = ScheduledKind::Read { parts, cuts: None };
        Scheduled::new(top, fields, Ragged::new(), Some(rows), kind)
    }

    /// Read a frame that is stored in strips.
    pub fn strips(read: ReadStrips) -> Result<Scheduled, FrameError> {
        not_ragged(&read.frame)?;
        let Some(((strip, coord), others)) = read.layout.top.split_first() else {
            return Err(FrameError::NotStored);
        };
        let sparse = read.layout.sparse();
        let listed = others.iter().map(|(role, _)| role);
        let listed: BTreeSet<_> = listed.chain(sparse.iter().map(|(role, _)| *role)).collect();
        if !listed.into_iter().eq(read.frame.roles().keys()) {
            return Err(FrameError::NotStored);
        }
        let mut top = vec![TopLevel {
            role: strip.clone(),
            dimension: read.strips()?,
            coord: coord.clone(),
        }];
        let mut ragged = Ragged::new();
        let mut over = |role: &Name, coord: &Coord| {
            if let Coord::Flat | Coord::Run = coord {
                ragged.insert(role.clone(), vec![strip.clone()]);
                read.places(role)
            } else {
                Ok(role_of(&read.frame, role)?.clone())
            }
        };
        for (role, coord) in others {
            let dimension = over(role, coord)?;
            top.push(TopLevel {
                role: role.clone(),
                dimension,
                coord: coord.clone(),
            });
        }
        let mut field = |name: &Name| {
            let stored = read.stored(name)?;
            let nested = stored.nested.iter().map(|(role, level)| {
                let dimension = match level {
                    Level::Dense => role_of(&read.frame, role)?.clone(),
                    Level::Sparse(coord) => over(role, coord)?,
                    Level::Numbered(_) => return Err(FrameError::NotStored),
                };
                Ok((role.clone(), dimension))
            });
            Ok(ScheduledField {
                name: name.clone(),
                ty: FieldType::Value(stored.value.clone()),
                nested: nested.collect::<Result<_, FrameError>>()?,
                stored: stored.stored.clone(),
                into: None,
                meaning: read.frame.clone(),
            })
        };
        let fields = read.fields.iter().map(&mut field);
        let fields = fields.collect::<Result<Vec<_>, FrameError>>()?;
        // With lists, the rows are not the coordinates of the frame.
        let rows = sparse.is_empty().then(|| read.frame.clone());
        let sparse = sparse.into_iter();
        let fills = read.fields.iter();
        let missing = Missing {
            rows: read.layout.rows == Rows::Some,
            sparse: sparse
                .map(|(role, coord)| (role.clone(), coord.clone()))
                .collect(),
            fills: fills
                .filter_map(|name| Some((name.clone(), read.fill(name)?.clone())))
                .collect(),
            optional: BTreeSet::new(),
        };
        let kind = ScheduledKind::Strips(read);
        Ok(Scheduled::new(top, fields, ragged, rows, kind)?.with_missing(missing))
    }

    /// The same read, with these partitions.
    pub fn cut(&self, cuts: Cuts) -> Result<Scheduled, FrameError> {
        let ScheduledKind::Read { parts, .. } = self.kind() else {
            return Err(FrameError::NotStored);
        };
        let [top] = self.top() else {
            return Err(FrameError::NotOneDimension(self.top().len()));
        };
        let is_key = matches!(
            top.dimension.kind(),
            DimensionKind::Discrete { key: Key::Fields(key), .. } if key.starts_with(&cuts.by)
        );
        let is_read = |name| {
            self.field(name)
                .is_some_and(|field| field.nested.is_empty())
        };
        if cuts.by.is_empty() || !is_key || !cuts.by.iter().all(|name| is_read(name)) {
            return Err(FrameError::BadCuts(top.role.clone()));
        }
        let is_whole = |cut: &Vec<Value>| cut.len() == cuts.by.len();
        let rises = |pair: &[Vec<Value>]| key_order(&pair[0], &pair[1]).is_lt();
        if !cuts.at.iter().all(is_whole) || !cuts.at.windows(2).all(rises) {
            return Err(FrameError::BadCuts(top.role.clone()));
        }
        let kind = ScheduledKind::Read {
            parts: parts.clone(),
            cuts: Some(cuts),
        };
        Ok(Scheduled(Arc::new(Node {
            kind,
            ..Node::clone(&self.0)
        })))
    }

    /// The rows where `keep` is true, in the same order.
    pub fn filter(&self, keep: &Expr, index: &str) -> Result<Scheduled, FrameError> {
        let [old] = self.top() else {
            return Err(FrameError::NotOneDimension(self.top().len()));
        };
        self.has_no_blocks()?;
        let on_rows: Vec<_> = self
            .fields()
            .iter()
            .filter(|field| field.nested.is_empty())
            .collect();
        let mut env = Env::default();
        for field in &on_rows {
            if let FieldType::Value(ty) = &field.ty {
                env.bind(field.field_ref(THIS), ty.clone(), [old.role.clone()].into());
            }
        }
        let typed = check(keep, &env)?;
        let rows = self.rows().ok_or(FrameError::NoRows)?;

        let at_rows = [(old.role.clone(), Via::Itself(old.dimension.clone()))];
        let kept = gather(rows, &on_rows, &at_rows)?.filter(keep, index)?;
        let kind = ScheduledKind::Filter {
            of: self.clone(),
            keep: typed,
            index: index.into(),
        };
        let coord = match &old.coord {
            Coord::Position | Coord::Kept => Coord::Kept,
            Coord::Key(key) => Coord::Key(key.clone()),
            Coord::Flat | Coord::Run => {
                unreachable!("rows with one have another variable too")
            }
        };
        self.remade(&kept, index, (coord, Stored::Coordinate), kind)
    }

    /// The rows in the order of some fields, which have to be all there is: entries do not come
    /// along.
    pub fn sort(&self, by: &[Name], index: &str) -> Result<Scheduled, FrameError> {
        let [old] = self.top() else {
            return Err(FrameError::NotOneDimension(self.top().len()));
        };
        self.has_no_blocks()?;
        let mut fields = self.fields().iter();
        if let Some(entries) = fields.find(|field| !field.nested.is_empty()) {
            return Err(FrameError::EntriesDoNotFollow(entries.name.clone()));
        }
        let rows = self.rows().ok_or(FrameError::NoRows)?;
        let on_rows: Vec<_> = self.fields().iter().collect();
        let at_rows = [(old.role.clone(), Via::Itself(old.dimension.clone()))];
        if let Coord::Key(_) = old.coord {
            return Err(FrameError::HoldsAKey(old.role.clone()));
        }
        let sorted = gather(rows, &on_rows, &at_rows)?.sort(by, index)?;
        let kind = ScheduledKind::Sort {
            of: self.clone(),
            by: by.to_vec(),
            index: index.into(),
        };
        self.remade(&sorted, index, (Coord::Position, Stored::Column), kind)
    }

    fn has_no_blocks(&self) -> Result<(), FrameError> {
        match self.0.ragged.keys().next() {
            Some(role) => Err(FrameError::BlocksMoved(role.clone())),
            None => Ok(()),
        }
    }

    /// The relation with the rows of `kept`, which a dimension constructor made from this one's, and
    /// every field. It says how the new coordinates are numbered, and where the index field is. A field
    /// that was the old coordinate is where the index field is too.
    fn remade(
        &self,
        kept: &Frame,
        index: &str,
        (coord, stored): (Coord, Stored),
        kind: ScheduledKind,
    ) -> Result<Scheduled, FrameError> {
        let [old] = self.top() else {
            return Err(FrameError::NotOneDimension(self.top().len()));
        };
        let dimension = kept.roles()[&old.role].clone();
        let mut fields = Vec::new();
        let mut made: Vec<(&[(Name, Dimension)], Frame)> = vec![(&[], kept.clone())];
        for field in self.fields() {
            let known = made.iter().find(|(nested, _)| *nested == field.nested);
            let meaning = if let Some((_, frame)) = known {
                frame.clone()
            } else {
                let mut via = vec![(old.role.clone(), Via::Index(kept.clone(), index.into()))];
                via.extend(
                    field
                        .nested
                        .iter()
                        .map(|(role, dimension)| (role.clone(), Via::Itself(dimension.clone()))),
                );
                let same = |other: &&ScheduledField| other.nested == field.nested;
                let together: Vec<_> = self.fields().iter().filter(same).collect();
                let frame = gather(&together[0].meaning, &together, &via)?;
                made.push((&field.nested, frame.clone()));
                frame
            };
            let ty = meaning
                .field(&field.name)
                .expect("every field was gathered");
            fields.push(ScheduledField {
                ty: ty.clone(),
                stored: match &field.stored {
                    Stored::Coordinate => stored.clone(),
                    other => other.clone(),
                },
                meaning,
                ..field.clone()
            });
        }
        let up = kept.field(index).expect("a filter makes its index field");
        fields.push(ScheduledField {
            name: index.into(),
            ty: up.clone(),
            nested: vec![],
            stored,
            into: Some(old.coord.clone()),
            meaning: kept.clone(),
        });
        let top = TopLevel {
            role: old.role.clone(),
            dimension,
            coord,
        };
        Scheduled::new(vec![top], fields, Ragged::new(), Some(kept.clone()), kind)
    }

    /// Store some entry fields as tiles. The roles are those of the strips and of the blocks of columns.
    pub fn tiles(tiles: Tiles, [strip, block]: [&str; 2]) -> Result<Scheduled, FrameError> {
        let [rows] = tiles.of.top() else {
            return Err(FrameError::NotOneDimension(tiles.of.top().len()));
        };
        // A value of a list has a 32-bit number.
        let cells = tiles.rows.checked_mul(tiles.cols);
        if !cells.is_some_and(|cells| (1..i32::MAX as usize).contains(&cells)) {
            return Err(FrameError::BadTiles(tiles.rows, tiles.cols));
        }
        let mut cols: Option<&(Name, Dimension)> = None;
        let mut fields = Vec::new();
        for name in &tiles.fields {
            let field = tiles.of.field(name);
            let field = field
                .ok_or_else(|| TypeError::UnknownField(FieldRef::new(THIS, name)))
                .map_err(FrameError::from)?;
            let ([nested], FieldType::Value(_)) = (&field.nested[..], &field.ty) else {
                return Err(FrameError::NotEntries(name.clone()));
            };
            if *cols.get_or_insert(nested) != nested || tiles.of.0.ragged.contains_key(&nested.0) {
                return Err(FrameError::NotEntries(name.clone()));
            }
            fields.push(field);
        }
        let (Some((col, _)), Some(first)) = (cols, fields.first()) else {
            return Err(FrameError::NoFields);
        };
        // Where a strip ends depends on how many rows each partition has, and a block of columns does not.
        let strips = Dimension::counted(strip);
        let blocks = Dimension::blocks(block);
        let places = |role: &Name, blocks: &Dimension| {
            let grid = Grid::new(&first.meaning, role, blocks)?;
            Ok((role.clone(), Dimension::places(grid, None)))
        };
        let nested: Vec<(Name, Dimension)> = [(&rows.role, &strips), (col, &blocks)]
            .map(|(role, blocks)| places(role, blocks))
            .into_iter()
            .collect::<Result<_, FrameError>>()?;
        let fields = fields.into_iter().map(|field| ScheduledField {
            nested: nested.clone(),
            stored: Stored::Column,
            ..field.clone()
        });
        let ragged = [(&rows.role, strip), (col, block)];
        let ragged = ragged.map(|(role, block)| (role.clone(), vec![block.into()]));
        let top = [(strip, strips), (block, blocks)].map(|(role, dimension)| TopLevel {
            role: role.into(),
            dimension,
            coord: Coord::Position,
        });
        let fields = fields.collect();
        let kind = ScheduledKind::Tiles(tiles.clone());
        let stored = Scheduled::new(top.into(), fields, ragged.into(), None, kind)?;
        Ok(stored.materialize())
    }

    /// The numbers of the blocks of a grid, over the role that the grid cuts.
    pub fn blocks(grid: &Grid) -> Result<Scheduled, FrameError> {
        let numbers = grid.numbers();
        let (role, dimension) = numbers.only_role()?;
        if dimension.is_counted() {
            return Err(FrameError::DependsOnRun(dimension.label().clone()));
        }
        let fields = numbers.fields().map(|(name, ty)| ScheduledField {
            name: name.clone(),
            ty: ty.clone(),
            nested: vec![],
            stored: Stored::Coordinate,
            into: None,
            meaning: numbers.clone(),
        });
        let top = TopLevel {
            role: role.clone(),
            dimension: dimension.clone(),
            coord: Coord::Position,
        };
        let kind = ScheduledKind::Blocks(grid.clone());
        Scheduled::new(vec![top], fields.collect(), Ragged::new(), None, kind)
    }

    /// The points of a continuous dimension.
    ///
    /// # Panics
    ///
    /// If the dimension is discrete.
    pub fn points(dimension: &Dimension) -> Result<Scheduled, FrameError> {
        let points = Frame::points(dimension)?;
        let fields = points.fields().map(|(name, ty)| ScheduledField {
            name: name.clone(),
            ty: ty.clone(),
            nested: vec![],
            stored: Stored::Coordinate,
            into: None,
            meaning: points.clone(),
        });
        let top = TopLevel {
            role: dimension.label().clone(),
            dimension: dimension.clone(),
            coord: Coord::Run,
        };
        let fields = fields.collect();
        Scheduled::new(
            vec![top],
            fields,
            Ragged::new(),
            None,
            ScheduledKind::Points,
        )
    }

    /// The relation a statement computes.
    pub fn statement(mut statement: ScheduledStatement<Expr>) -> Result<Scheduled, FrameError> {
        // Lists that are added to a frame have the places of its own.
        let own: Vec<(Name, Name)> = added_to(&statement).collect();
        let base = statement.extends.clone();
        let mut inputs = statement.inputs.iter_mut();
        if let Some(input) = inputs.find(|input| Some(&input.name) == base.as_ref()) {
            for (role, var) in own {
                let at = input.at.entry(role);
                at.or_insert(ScheduledSubscript::Var(var));
            }
        }
        let Variables { coords, within } = Variables::new(&statement)?;
        for (_, target) in &statement.top {
            let Target::Flat { block, place } = target else {
                continue;
            };
            if within.get(place).map(Vec::as_slice) != Some(std::slice::from_ref(block)) {
                return Err(FrameError::NotInItsBlock(place.clone()));
            }
            if coords.get(place) != Some(&Coord::Flat) {
                return Err(FrameError::NotNumbered(place.clone()));
            }
        }
        let mut fields = extended(&statement)?;
        let mut ragged = ragged(&statement, &within)?;
        let erased = Erased::new(&statement, &within)?;
        fields.extend(erased.groups.iter().flat_map(Grouped::key));
        // Outputs with the same nested variables are fields of one unscheduled frame. An index field that is
        // looked for is one by itself.
        let mut made: Vec<(&[(Name, Name)], Frame)> = Vec::new();
        for output in &statement.outputs {
            let known = made.iter().find(|(nested, _)| *nested == output.nested);
            let meaning = if let ScheduledBody::Lookup(lookup) = &output.body {
                erased.lookup(&statement, output, lookup)?
            } else if let ScheduledBody::Interval(lookup) = &output.body {
                erased.interval(&statement, output, lookup)?
            } else if let ScheduledBody::Point(locus, genome) = &output.body {
                erased.point(&statement, output, locus, genome)?
            } else if let Some((_, frame)) = known {
                frame.clone()
            } else {
                let same = |other: &&ScheduledOutput<Expr>| {
                    let is_alone = matches!(
                        other.body,
                        ScheduledBody::Lookup(_)
                            | ScheduledBody::Point(..)
                            | ScheduledBody::Interval(_)
                    );
                    other.nested == output.nested && !is_alone
                };
                let together: Vec<_> = statement.outputs.iter().filter(same).collect();
                let frame = erased.frame(&statement, &together)?;
                made.push((&output.nested, frame.clone()));
                frame
            };
            let into = held(&statement, &output.body, &coords);
            if let Some(Coord::Key(_)) = into {
                return Err(FrameError::HoldsAKey(output.name.clone()));
            }
            let ty = meaning.field(&output.name);
            let ty = ty.expect("every output is a field").clone();
            let nested = output.nested.iter();
            let nested =
                nested.map(|(role, var)| Ok((role.clone(), statement.dimension(var)?.clone())));
            fields.push(ScheduledField {
                name: output.name.clone(),
                ty: match places_held(&statement, &output.body)? {
                    Some(places) => FieldType::Index(places),
                    None => ty,
                },
                nested: nested.collect::<Result<_, FrameError>>()?,
                stored: Stored::Column,
                into,
                meaning,
            });
        }
        let top = statement
            .top
            .iter()
            .map(|(role, target)| {
                let var = match target {
                    Target::Var(var) => var,
                    Target::Group(_) => {
                        let groups = erased.groups.iter().find(|groups| groups.role == *role);
                        return Ok(groups.expect("one for each target").top());
                    }
                    Target::Through(index) => {
                        let index = statement.field(index)?;
                        let (FieldType::Index(ty), Some(coord)) = (&index.ty, &index.into) else {
                            return Err(FrameError::NotAnIndexField(index.field_ref(THIS)));
                        };
                        return Ok(TopLevel {
                            role: role.clone(),
                            dimension: ty.into.clone(),
                            coord: coord.clone(),
                        });
                    }
                    // It was looked at first.
                    Target::Flat { place, .. } => {
                        return Ok(TopLevel {
                            role: role.clone(),
                            dimension: statement.dimension(place)?.flat().clone(),
                            coord: Coord::Position,
                        });
                    }
                };
                // Not a variable no input is read at, which is an error by now if there is an output.
                let coord = coords.get(var).cloned();
                Ok(TopLevel {
                    role: role.clone(),
                    dimension: statement.dimension(var)?.clone(),
                    coord: coord.ok_or_else(|| FrameError::VariableNotRead(var.clone()))?,
                })
            })
            .collect::<Result<_, FrameError>>()?;
        let base = statement.extends.as_ref();
        let base = base.map(|base| statement.input(base)).transpose()?;
        let rows = base.and_then(|base| base.frame.rows().cloned());
        for (role, others) in base.iter().flat_map(|base| &base.frame.0.ragged) {
            depend(&mut ragged, role, others.clone())?;
        }
        let statement = in_order(erased.typed(statement)?)?;
        let missing = missing(&statement, &coords)?;
        let numbered = numbered(&statement, &coords, &missing);
        let kind = ScheduledKind::Statement(statement);
        let made = Scheduled::new(top, fields, ragged, rows, kind)?.with_missing(missing);
        Ok(Scheduled(Arc::new(Node {
            numbered,
            ..Node::clone(&made.0)
        })))
    }

    fn with_missing(self, missing: Missing) -> Scheduled {
        Scheduled(Arc::new(Node {
            missing,
            ..Node::clone(&self.0)
        }))
    }

    /// The same frame, computed before the frames that read it. With an empty first bracket it is
    /// then one value in their plans.
    #[must_use]
    pub fn materialize(&self) -> Scheduled {
        Scheduled(Arc::new(Node {
            materialized: true,
            ..Node::clone(&self.0)
        }))
    }

    /// The same frame, whose rows are brought together in this many tasks before they are reduced. Each of
    /// them is given the rows of several partitions, and has the threads of a whole worker.
    #[must_use]
    pub fn in_tasks(&self, count: usize) -> Scheduled {
        Scheduled(Arc::new(Node {
            tasks: Some(count),
            ..Node::clone(&self.0)
        }))
    }

    /// The same frame, computed in boxes. A box has this many blocks of each variable that is over blocks, or
    /// what is left of them at the end, and is a task that has the threads of a whole worker. A box that is cut
    /// along a variable that is reduced has a part of the result, and the parts are combined.
    pub fn in_boxes(&self, sizes: &[(Name, usize)]) -> Result<Scheduled, FrameError> {
        let bad = || FrameError::BadBoxes(boxes(sizes));
        let ScheduledKind::Statement(statement) = self.kind() else {
            return Err(bad());
        };
        let grids = statement.vars.iter();
        let grids: Vec<&Grid> = grids.filter_map(|(_, over)| over.grid()).collect();
        let blocks = statement.vars.iter();
        let blocks = blocks.filter(|(_, over)| grids.iter().any(|grid| grid.blocks() == over));
        let blocks: BTreeSet<&Name> = blocks.map(|(var, _)| var).collect();
        let sized: BTreeSet<&Name> = sizes.iter().map(|(var, _)| var).collect();
        let is_whole = sized.len() == sizes.len() && sizes.iter().all(|(_, size)| *size > 0);
        if !is_whole || blocks != sized || blocks.is_empty() {
            return Err(bad());
        }
        Ok(Scheduled(Arc::new(Node {
            boxes: Some(sizes.to_vec()),
            ..Node::clone(&self.0)
        })))
    }

    /// The same frame, without the rows that its weight lets nothing through to. They read as what the
    /// aggregator gives for nothing. It is one weight for every output, along top-level variables only, so it
    /// says for each row whether it is there.
    pub fn leave_out(&self) -> Result<Scheduled, FrameError> {
        let none = || FrameError::NoRowsToLeaveOut;
        let ScheduledKind::Statement(statement) = self.kind() else {
            return Err(none());
        };
        let top = statement.top.iter();
        let top: BTreeSet<&Name> = top.filter_map(|(_, target)| target.var()).collect();
        let weight = statement.weight().ok_or_else(none)?;
        let is_told = weight.varies().iter().all(|var| top.contains(var));
        let is_reduced = |output: &ScheduledOutput| output.aggregator.is_some();
        if *weight.ty() != HailType::Bool
            || !is_told
            || !statement.outputs.iter().all(is_reduced)
            || statement.extends.is_some()
        {
            return Err(none());
        }
        let fills = statement.outputs.iter().map(|output| {
            let aggregator = aggregator_of(output).expect("it was looked at");
            (output.name.clone(), aggregator.empty())
        });
        let missing = Missing {
            rows: true,
            fills: fills.collect(),
            ..self.0.missing.clone()
        };
        Ok(Scheduled(Arc::new(Node {
            leaves_out: true,
            missing,
            ..Node::clone(&self.0)
        })))
    }

    fn new(
        top: Vec<TopLevel>,
        fields: Vec<ScheduledField>,
        ragged: Ragged,
        rows: Option<Frame>,
        kind: ScheduledKind,
    ) -> Result<Scheduled, FrameError> {
        // Roles and fields are all columns of one relation.
        let mut names = BTreeSet::new();
        let roles = top.iter().map(|top| &top.role);
        for name in roles.chain(fields.iter().map(|field| &field.name)) {
            if !names.insert(name) {
                return Err(FrameError::RepeatedName(name.clone()));
            }
        }
        let mut dimensions = BTreeMap::new();
        for (role, dimension) in fields.iter().flat_map(|field| &field.nested) {
            if dimensions.entry(role).or_insert(dimension) != &dimension {
                return Err(FrameError::TwoDimensions(role.clone()));
            }
        }
        // Only places in a block are ragged so far, and work is cut along blocks, so those are top-level.
        let block_at = |role: &Name, grid: &Grid| {
            let [block] = &ragged.get(role)?[..] else {
                return None;
            };
            let is_block = |top: &TopLevel| top.role == *block && top.dimension == *grid.blocks();
            top.iter().position(is_block)
        };
        let tops = top.iter().map(|top| (&top.role, &top.dimension));
        for (i, (role, dimension)) in tops.chain(dimensions).enumerate() {
            let is_in_order = match dimension.grid() {
                Some(grid) => block_at(role, grid).is_some_and(|at| at < i),
                None => !ragged.contains_key(role),
            };
            if !is_in_order {
                return Err(FrameError::NotInItsBlock(role.clone()));
            }
        }
        let has_own = fields.iter().any(|field| field.nested.is_empty());
        let rows = match (&rows, fields.first()) {
            (None, Some(field)) if !has_own && ragged.is_empty() => {
                Some(rows_of(&field.meaning, &top)?)
            }
            _ => rows,
        };
        Ok(Scheduled(Arc::new(Node {
            top,
            fields,
            ragged,
            numbered: BTreeMap::new(),
            kind,
            materialized: false,
            tasks: None,
            boxes: None,
            leaves_out: false,
            rows,
            missing: Missing::default(),
        })))
    }

    /// An unscheduled frame over the first bracket, which lists the rows.
    pub(crate) fn rows(&self) -> Option<&Frame> {
        let mut fields = self.fields().iter();
        let on_rows = fields.find(|field| field.nested.is_empty());
        on_rows.map(|field| &field.meaning).or(self.0.rows.as_ref())
    }

    /// The roles that the extent of a role depends on, outer to inner. There are none unless it is ragged.
    pub fn depends_on(&self, role: &str) -> &[Name] {
        self.0.ragged.get(role).map_or(&[], Vec::as_slice)
    }

    /// The roles of what a field means. A block and a place in it are one coordinate, under the role of the
    /// place, of the dimension that is cut.
    fn erased_roles(&self, field: &ScheduledField) -> Vec<(Name, Dimension)> {
        let top = self.top().iter().map(|top| (&top.role, &top.dimension));
        let nested = field.nested.iter();
        let roles = top.chain(nested.map(|(role, dimension)| (role, dimension)));
        let told = roles.clone().flat_map(|(role, _)| self.depends_on(role));
        let told: BTreeSet<&Name> = told.collect();
        let roles = roles.filter(|(role, _)| !told.contains(role));
        roles
            .map(|(role, dimension)| (role.clone(), dimension.flat().clone()))
            .collect()
    }

    /// The first bracket, outer to inner.
    pub fn top(&self) -> &[TopLevel] {
        &self.0.top
    }

    pub fn fields(&self) -> &[ScheduledField] {
        &self.0.fields
    }

    pub fn field(&self, name: &str) -> Option<&ScheduledField> {
        self.fields().iter().find(|field| *field.name == *name)
    }

    pub fn kind(&self) -> &ScheduledKind {
        &self.0.kind
    }

    pub fn is_materialized(&self) -> bool {
        self.0.materialized
    }

    /// The number that [`in_tasks`](Self::in_tasks) was given.
    pub fn tasks(&self) -> Option<usize> {
        self.0.tasks
    }

    /// What [`in_boxes`](Self::in_boxes) was given.
    pub fn boxes(&self) -> Option<&[(Name, usize)]> {
        self.0.boxes.as_deref()
    }

    /// The weight that says which rows are there, if [`leave_out`](Self::leave_out) was called.
    pub fn left_by(&self) -> Option<&TypedExpr> {
        match self.kind() {
            ScheduledKind::Statement(statement) if self.0.leaves_out => statement.weight(),
            _ => None,
        }
    }

    /// How the places of a nested role are stored, if its lists have only some of them.
    pub fn sparse(&self, role: &Name) -> Option<&Coord> {
        self.0.missing.sparse.get(role)
    }

    /// How the coordinates are stored that a nested role has next to its lists, if those have every place.
    pub fn numbered(&self, role: &Name) -> Option<&Coord> {
        self.0.numbered.get(role)
    }

    pub(super) fn numbered_roles(&self) -> impl Iterator<Item = &Name> {
        self.0.numbered.keys()
    }

    fn level(&self, role: &Name) -> Level {
        let sparse = self.sparse(role).cloned().map(Level::Sparse);
        let numbered = || self.numbered(role).cloned().map(Level::Numbered);
        sparse.or_else(numbered).unwrap_or(Level::Dense)
    }

    /// What a field reads as where nothing is stored, or `None` if something always is.
    pub fn fill(&self, field: &Name) -> Option<&Value> {
        self.0.missing.fills.get(field)
    }

    /// Whether this statement visits the rows that an input does not have too, and reads its fills there.
    pub fn is_optional(&self, input: &Name) -> bool {
        self.0.missing.optional.contains(input)
    }

    /// Whether the frames that read this one have it as a value in their plans.
    pub fn is_value(&self) -> bool {
        self.is_materialized() && self.top().is_empty()
    }

    /// The columns of the relation.
    pub fn layout(&self) -> Layout {
        let rows = match self.0.missing.rows {
            true => Rows::Some,
            false => Rows::Every,
        };
        let top = self
            .top()
            .iter()
            .map(|top| (top.role.clone(), top.coord.clone()));
        let fields = self.fields().iter().map(|field| StoredField {
            name: field.name.clone(),
            value: match &field.ty {
                FieldType::Value(ty) => ty.clone(),
                FieldType::Index(ty) => index_values(&ty.into),
            },
            nested: field
                .nested
                .iter()
                .map(|(role, _)| (role.clone(), self.level(role)))
                .collect(),
            fill: self.fill(&field.name).cloned(),
            stored: field.stored.clone(),
        });
        Layout {
            top: top.collect(),
            rows,
            fields: fields.collect(),
        }
    }

    /// The frames this one is made from.
    pub fn inputs(&self) -> Vec<&Scheduled> {
        match self.kind() {
            ScheduledKind::Read { parts, .. } => parts
                .iter()
                .flat_map(|part| &part.nested)
                .filter_map(|(_, places)| match places {
                    Places::Every(_) => None,
                    Places::At { frame, .. } => Some(frame),
                })
                .collect(),
            ScheduledKind::Strips(_) | ScheduledKind::Blocks(_) | ScheduledKind::Points => vec![],
            ScheduledKind::Filter { of, .. }
            | ScheduledKind::Sort { of, .. }
            | ScheduledKind::Tiles(Tiles { of, .. }) => vec![of],
            ScheduledKind::Statement(statement) => {
                statement.inputs.iter().map(|input| &input.frame).collect()
            }
        }
    }
}

/// The sizes of a box as they are written: `cb: 2, cb2: 1, st: 32`.
pub(super) fn boxes(sizes: &[(Name, usize)]) -> String {
    let sizes = sizes.iter().map(|(var, size)| format!("{var}: {size}"));
    sizes.collect::<Vec<_>>().join(", ")
}

fn role_of<'a>(frame: &'a Frame, role: &str) -> Result<&'a Dimension, FrameError> {
    frame
        .roles()
        .get(role)
        .ok_or_else(|| FrameError::UnknownRole {
            input: THIS.into(),
            role: role.into(),
        })
}

fn read_part(top: &[TopLevel], part: &ReadPart) -> Result<Vec<ScheduledField>, FrameError> {
    let mut nested = Vec::new();
    let mut via = Vec::new();
    for top in top {
        let dimension = role_of(&part.frame, &top.role)?;
        if *dimension != top.dimension {
            return Err(FrameError::WrongDimension {
                subscript: top.role.to_string(),
                role: top.role.clone(),
                expected: dimension.label().clone(),
                found: top.dimension.label().clone(),
            });
        }
        via.push((top.role.clone(), Via::Itself(dimension.clone())));
    }
    for (role, places) in &part.nested {
        let stored = role_of(&part.frame, role)?;
        let (dimension, by) = match places {
            Places::Every(_) => (stored.clone(), Via::Itself(stored.clone())),
            Places::At { frame, field, .. } => {
                let not_a_value = || FrameError::NotAValue(role.clone());
                let index = frame.field(field).ok_or_else(not_a_value)?;
                let (FieldType::Index(ty), [(_, dimension)]) = (&index.ty, &index.nested[..])
                else {
                    return Err(not_a_value());
                };
                if !frame.is_value() {
                    return Err(not_a_value());
                }
                if ty.into != *stored {
                    return Err(FrameError::WrongDimension {
                        subscript: field.to_string(),
                        role: role.clone(),
                        expected: stored.label().clone(),
                        found: ty.into.label().clone(),
                    });
                }
                if index.into != Some(Coord::Position) {
                    return Err(FrameError::TwoNumberings(role.clone()));
                }
                let by = Via::Index(index.meaning.clone(), field.clone());
                (dimension.clone(), by)
            }
        };
        nested.push((role.clone(), dimension));
        via.push((role.clone(), by));
    }
    let is_missing = |role: &&Name| !via.iter().any(|(given, _)| given == *role);
    if !part.fields.is_empty()
        && let Some(role) = part.frame.roles().keys().find(is_missing)
    {
        return Err(FrameError::MissingSubscript {
            input: THIS.into(),
            role: role.clone(),
        });
    }
    let stored = part
        .fields
        .iter()
        .map(|name| {
            let ty = part.frame.field(name).ok_or_else(|| {
                FrameError::Type(TypeError::UnknownField(FieldRef::new(THIS, name)))
            })?;
            Ok(ScheduledField {
                name: name.clone(),
                ty: ty.clone(),
                nested: nested.clone(),
                stored: Stored::Column,
                into: None,
                meaning: part.frame.clone(),
            })
        })
        .collect::<Result<Vec<_>, FrameError>>()?;
    let reads_every = via.iter().all(|(_, via)| matches!(via, Via::Itself(_)));
    if reads_every || stored.is_empty() {
        return Ok(stored);
    }
    let meaning = gather(&part.frame, &stored.iter().collect::<Vec<_>>(), &via)?;
    let gathered = stored.into_iter().map(|field| ScheduledField {
        meaning: meaning.clone(),
        ..field
    });
    Ok(gathered.collect())
}

/// How a role is read when fields are gathered into one unscheduled frame.
enum Via {
    /// At a variable over the dimension it has.
    Itself(Dimension),
    /// Through an index field of a frame over one dimension, which becomes the role's dimension.
    Index(Frame, Name),
}

/// One unscheduled frame with these fields, which all have the roles of `via`. If there are none,
/// `lists` still has the coordinates.
fn gather(
    lists: &Frame,
    fields: &[&ScheduledField],
    via: &[(Name, Via)],
) -> Result<Frame, FrameError> {
    let mut inputs: Vec<Input> = Vec::new();
    let mut vars = Vec::new();
    let mut at = BTreeMap::new();
    for (role, via) in via {
        let (dimension, subscript) = match via {
            Via::Itself(dimension) => (dimension.clone(), Subscript::Var(role.clone())),
            Via::Index(frame, index) => {
                let (from, dimension) = frame.roles().first_key_value().expect("one dimension");
                let name = Name::from(format!("by {role}"));
                inputs.push(Input {
                    name: name.clone(),
                    frame: frame.clone(),
                    at: [(from.clone(), Subscript::Var(role.clone()))].into(),
                });
                let through = FieldRef::new(&name, index);
                (dimension.clone(), Subscript::Through(through))
            }
        };
        vars.push((role.clone(), dimension));
        at.insert(role.clone(), subscript);
    }
    if fields.is_empty() {
        inputs.push(Input {
            name: "rows".into(),
            frame: lists.clone(),
            at: at.clone(),
        });
    }
    let mut outputs = Vec::new();
    let mut values = Vec::new();
    for field in fields {
        let known = inputs
            .iter()
            .find(|input| input.frame == field.meaning && input.at == at);
        let input = if let Some(input) = known {
            input.name.clone()
        } else {
            let name = Name::from(format!("of {}", inputs.len()));
            inputs.push(Input {
                name: name.clone(),
                frame: field.meaning.clone(),
                at: at.clone(),
            });
            name
        };
        outputs.push((field.name.clone(), None));
        values.push(match &field.ty {
            FieldType::Value(_) => Body::Term(Term::value(Expr::Field(field.field_ref(&input)))),
            FieldType::Index(_) => Body::Index(Subscript::Through(field.field_ref(&input))),
        });
    }
    let to = via
        .iter()
        .map(|(role, _)| (role.clone(), Subscript::Var(role.clone())))
        .collect();
    Frame::index(Statement {
        branches: vec![Branch {
            vars,
            inputs,
            clauses: vec![],
            values,
            to,
        }],
        outputs,
    })
}

impl<E> ScheduledStatement<E> {
    pub fn input(&self, name: &str) -> Result<&ScheduledInput, FrameError> {
        let input = self.inputs.iter().find(|input| *input.name == *name);
        input.ok_or_else(|| FrameError::UnknownInput(name.into()))
    }

    /// A field of an input.
    pub fn field(&self, field: &FieldRef) -> Result<&ScheduledField, FrameError> {
        let found = self.input(&field.input)?.frame.field(&field.field);
        found.ok_or_else(|| TypeError::UnknownField(field.clone()).into())
    }

    pub fn dimension(&self, var: &Name) -> Result<&Dimension, FrameError> {
        let found = self.vars.iter().find(|(name, _)| name == var);
        let (_, dimension) = found.ok_or_else(|| FrameError::UnknownVariable(var.clone()))?;
        Ok(dimension)
    }
}

impl ScheduledStatement {
    /// The weight of every output, if they have one and it is the same.
    pub fn weight(&self) -> Option<&TypedExpr> {
        let mut weights = self.outputs.iter().map(|output| match &output.body {
            ScheduledBody::Term(term) => term.weight.as_ref(),
            _ => None,
        });
        let first = weights.next()??;
        let written = |weight: &TypedExpr| weight.rename(&FieldRef::clone);
        let is_first = |weight: &TypedExpr| written(weight) == written(first);
        weights
            .all(|weight| weight.is_some_and(is_first))
            .then_some(first)
    }
}

/// What the reads of a statement say about its variables, which has to be the same in every input.
struct Variables {
    /// How the coordinates of each are stored.
    coords: BTreeMap<Name, Coord>,
    /// For each ragged one, those that its extent depends on.
    within: Ragged,
}

impl Variables {
    fn new(statement: &ScheduledStatement<Expr>) -> Result<Variables, FrameError> {
        let mut coords = BTreeMap::new();
        let mut within = Ragged::new();
        for input in &statement.inputs {
            for (role, at) in &input.at {
                let (dimension, coord) = input.role(role)?;
                let wrong = |subscript: String, found: &Dimension| FrameError::WrongDimension {
                    subscript,
                    role: role.clone(),
                    expected: dimension.label().clone(),
                    found: found.label().clone(),
                };
                // The variables that a ragged role is read in.
                let blocks = input.frame.depends_on(role).iter();
                let blocks = blocks.map(|block| input.var(block).cloned());
                let blocks: Option<Vec<Name>> = blocks.collect();
                let blocks = blocks.ok_or_else(|| FrameError::NotInItsBlock(role.clone()))?;
                match at {
                    ScheduledSubscript::Var(var) => {
                        // What the statement means does not tell places from what they are places of, and
                        // can have no variable for the block.
                        // Those of a continuous dimension are its points, so what is over all of them is read there too.
                        let over = statement.dimension(var)?;
                        let is_point = dimension.domain().is_some() && over.flat() == dimension;
                        if over != dimension && !is_point {
                            return Err(wrong(var.to_string(), over));
                        }
                        if !blocks.is_empty() {
                            depend(&mut within, var, blocks)?;
                        }
                        if *coords.entry(var.clone()).or_insert_with(|| coord.clone()) != coord {
                            return Err(FrameError::TwoNumberings(var.clone()));
                        }
                    }
                    ScheduledSubscript::Through(index) => {
                        let field = statement.field(index)?;
                        let (FieldType::Index(ty), Some(into)) = (&field.ty, &field.into) else {
                            return Err(FrameError::NotAnIndexField(index.clone()));
                        };
                        // The places in a block that are stored as numbers of the dimension that is cut are
                        // found by those too.
                        let is_flat = dimension.grid().is_some() && ty.into == *dimension.flat();
                        let is_place = ty.into.grid().or(dimension.grid()).is_some();
                        if is_place && !is_flat && ty.into != *dimension {
                            return Err(wrong(index.to_string(), &ty.into));
                        }
                        let from = statement.input(&index.input)?;
                        let roles = from.frame.top().iter().map(|top| &top.role);
                        let vars: Vec<&Name> = roles.filter_map(|role| from.var(role)).collect();
                        if !blocks.iter().all(|block| vars.contains(&block)) {
                            return Err(FrameError::NotInItsBlock(role.clone()));
                        }
                        let coord = match coord {
                            Coord::Flat if is_flat => Coord::Position,
                            coord => coord,
                        };
                        if *into != coord {
                            return Err(FrameError::TwoNumberings(index.field.clone()));
                        }
                    }
                    // It finds a row by its key, however that is numbered.
                    ScheduledSubscript::Lookup(_) => {}
                }
            }
        }
        Ok(Variables { coords, within })
    }
}

impl ScheduledInput {
    /// What a role of either bracket is over, and how its coordinates are stored.
    fn role(&self, role: &Name) -> Result<(&Dimension, Coord), FrameError> {
        let mut top = self.frame.top().iter();
        if let Some(top) = top.find(|top| top.role == *role) {
            return Ok((&top.dimension, top.coord.clone()));
        }
        let mut nested = self.frame.fields().iter().flat_map(|field| &field.nested);
        let nested = nested.find(|(nested, _)| nested == role);
        let (_, dimension) = nested.ok_or_else(|| FrameError::UnknownRole {
            input: self.name.clone(),
            role: role.clone(),
        })?;
        // A list counts from 0, in its block if it has the places of one, unless its coordinates are next to it.
        let coord = self.frame.level(role).listed().cloned();
        Ok((dimension, coord.unwrap_or(Coord::Position)))
    }
}

/// Say what a role or a variable depends on, which has to be the same wherever it is said.
fn depend(ragged: &mut Ragged, name: &Name, others: Vec<Name>) -> Result<(), FrameError> {
    let known = ragged.entry(name.clone()).or_insert_with(|| others.clone());
    if *known == others {
        Ok(())
    } else {
        Err(FrameError::TwoBlocks(name.clone()))
    }
}

/// The ragged roles that the outputs of a statement have. Each output that keeps a ragged variable also
/// keeps those that it depends on.
fn ragged(statement: &ScheduledStatement<Expr>, within: &Ragged) -> Result<Ragged, FrameError> {
    let mut ragged = Ragged::new();
    let top = statement.top.iter();
    let top = top.filter_map(|(role, target)| Some((role, target.var()?)));
    let nested = statement.outputs.iter().flat_map(|output| &output.nested);
    for (role, var) in top.clone().chain(nested.map(|(role, var)| (role, var))) {
        let Some(blocks) = within.get(var) else {
            continue;
        };
        let kept = blocks.iter().map(|block| {
            let mut top = top.clone();
            Some(top.find(|(_, var)| *var == block)?.0.clone())
        });
        let kept: Option<Vec<Name>> = kept.collect();
        let kept = kept.ok_or_else(|| FrameError::NotInItsBlock(role.clone()))?;
        depend(&mut ragged, role, kept)?;
    }
    Ok(ragged)
}

/// The type of an output that holds places in a block. What it means holds coordinates of the dimension that
/// is cut.
fn places_held(
    statement: &ScheduledStatement<Expr>,
    body: &ScheduledBody<Expr>,
) -> Result<Option<IndexType>, FrameError> {
    let into = match body {
        ScheduledBody::Index(Subscript::Var(var)) => statement.dimension(var)?,
        ScheduledBody::Index(Subscript::Through(index)) => match &statement.field(index)?.ty {
            FieldType::Index(ty) => &ty.into,
            FieldType::Value(_) => return Ok(None),
        },
        _ => return Ok(None),
    };
    // Every block has a first place.
    Ok(into.grid().map(|_| IndexType {
        into: into.clone(),
        one_to_one: false,
        onto: false,
        keeps_order: false,
        never_na: false,
    }))
}

/// How the coordinates that an output holds are numbered, if it is an index field.
fn held(
    statement: &ScheduledStatement<Expr>,
    body: &ScheduledBody<Expr>,
    coords: &BTreeMap<Name, Coord>,
) -> Option<Coord> {
    match body {
        ScheduledBody::Term(_) | ScheduledBody::Branches(_) => None,
        ScheduledBody::Point(..) => Some(Coord::Run),
        ScheduledBody::Index(Subscript::Var(var)) => coords.get(var).cloned(),
        ScheduledBody::Index(Subscript::Through(index)) => {
            statement.field(index).ok()?.into.clone()
        }
        // The key is in lists.
        ScheduledBody::Lookup(_) | ScheduledBody::Interval(_) => Some(Coord::Position),
    }
}

fn aggregator_of(output: &ScheduledOutput) -> Option<Arc<dyn Aggregator>> {
    let args = output.body.terms().first()?.args.iter();
    let types: Vec<HailType> = args.map(|arg| arg.ty().clone()).collect();
    aggregators::resolve(output.aggregator.as_ref()?, &types)
}

/// What a statement has nothing for, by what its inputs do not have.
fn missing(
    statement: &ScheduledStatement,
    coords: &BTreeMap<Name, Coord>,
) -> Result<Missing, FrameError> {
    let base = statement.extends.as_ref();
    let base_frame = base.map(|base| Ok::<_, FrameError>(&statement.input(base)?.frame));
    let base_frame = base_frame.transpose()?;
    // A Lookup reads `NA` where it finds nothing, and the rows that a weight leaves out are read only behind
    // an `if`, which `lower` checks.
    let is_told = |input: &ScheduledInput| input.lookup().is_none() && !input.frame.0.leaves_out;
    // Nothing is sent from where the index field that says where to is `NA`.
    let is_target = |input: &ScheduledInput| {
        let mut top = statement.top.iter();
        top.any(|(_, target)| match target {
            Target::Through(field) if field.input == input.name => {
                input.frame.fill(&field.field) == Some(&Value::NA)
            }
            _ => false,
        })
    };
    let operand = |input: &ScheduledInput| {
        let missing = &input.frame.0.missing;
        let has_lists = missing
            .sparse
            .keys()
            .any(|role| input.at.contains_key(role));
        let is_operand = is_told(input) && !is_target(input);
        (is_operand && (missing.rows || has_lists)).then(|| missing.fills.clone())
    };
    let aggregators: Vec<_> = statement.outputs.iter().map(aggregator_of).collect();
    let branches = statement
        .outputs
        .iter()
        .map(|output| output.body.branches());
    let mut optional = BTreeSet::new();
    let mut found: Option<(Vec<&Name>, Decision)> = None;
    for branch in 0..branches.max().unwrap_or(0) {
        let sent = statement.outputs.iter().zip(&aggregators);
        let sent = sent.filter_map(|(output, aggregator)| {
            let term = output.body.terms().get(branch)?;
            let sent = Sent {
                args: &term.args,
                weight: term.weight.as_ref(),
                aggregator: aggregator.as_deref(),
            };
            Some((&output.name, sent))
        });
        let (names, sent): (Vec<&Name>, Vec<Sent>) = sent.unzip();
        // Each branch loops over what it reads.
        let is_alone = statement
            .outputs
            .iter()
            .all(|output| output.body.branches() == 1);
        let reads = |input: &ScheduledInput| {
            let exprs = sent
                .iter()
                .flat_map(|sent| sent.args.iter().chain(sent.weight));
            let mut read = exprs.flat_map(TypedExpr::fields_read);
            is_alone || read.any(|field| field.input == input.name)
        };
        let operands = statement.inputs.iter().filter(|input| reads(input));
        let operands = operands.map(|input| {
            let fills = operand(input);
            Operand {
                input: &input.name,
                rows: match fills {
                    Some(_) => Rows::Some,
                    None => Rows::Every,
                },
                fills: fills.unwrap_or_default(),
            }
        });
        let operands: Vec<Operand> = operands.collect();
        let decision = decide(&sent, &operands, base);
        let kinds = operands.iter().zip(&decision.kinds);
        let kinds = kinds.filter(|(_, kind)| **kind == InputKind::Optional);
        optional.extend(kinds.map(|(operand, _)| operand.input.clone()));
        let is_missing = decision.rows == Rows::Some;
        if found
            .as_ref()
            .is_none_or(|(_, first)| is_missing && first.rows == Rows::Every)
        {
            found = Some((names, decision));
        }
    }

    // A list that is made at the places of another has those.
    let mut sparse = BTreeMap::new();
    let maps = statement.outputs.iter();
    let maps = maps.filter(|output| output.aggregator.is_none());
    for (role, var) in maps.flat_map(|output| &output.nested) {
        for input in statement.inputs.iter().filter(|input| is_told(input)) {
            let mut lists = input.frame.0.missing.sparse.iter();
            let is_there = |(role, _): &(&Name, &Coord)| input.var(role) == Some(var);
            if let Some((_, coord)) = lists.find(is_there)
                && !optional.contains(&input.name)
            {
                sparse.insert(role.clone(), coord.clone());
            }
        }
    }
    // What is looked up at the points of a continuous dimension has a run for each interval that it finds.
    let mut runs: BTreeSet<&Name> = BTreeSet::new();
    for output in &statement.outputs {
        if let (ScheduledBody::Interval(_), [(role, var)]) = (&output.body, &output.nested[..])
            && coords.get(var) == Some(&Coord::Run)
        {
            runs.insert(&output.name);
            sparse.insert(role.clone(), Coord::Run);
        }
    }
    // Whether an input that has nothing somewhere has no row for it, and not only a place that is in no list.
    let has_no_row = |input: &ScheduledInput| {
        let missing = &input.frame.0.missing;
        let mut top = statement
            .top
            .iter()
            .filter_map(|(_, target)| target.along());
        let is_listed = |var| {
            let mut roles = missing.sparse.keys();
            roles.any(|role| input.var(role) == Some(var))
        };
        is_told(input) && (missing.rows || top.any(is_listed))
    };
    let is_through = |(_, target): &(Name, Target)| matches!(target, Target::Through(_));
    let combines = aggregators.iter().any(Option::is_some);
    let rows = match (base_frame, &found) {
        (Some(base), _) => base.0.missing.rows,
        _ if combines && statement.top.iter().any(is_through) => true,
        // There is one row, whatever was reduced.
        _ if statement.top.is_empty() => false,
        (None, Some((_, decision))) if decision.rows == Rows::Some => {
            let inputs = statement.inputs.iter();
            let mut required = inputs.filter(|input| !optional.contains(&input.name));
            // If each is optional, a row that one has is there.
            required.any(has_no_row) || statement.inputs.iter().all(has_no_row)
        }
        (None, _) => false,
    };
    let mut fills = BTreeMap::new();
    for output in &statement.outputs {
        let mut nested = output.nested.iter();
        if !rows && !nested.any(|(role, _)| sparse.contains_key(role)) {
            continue;
        }
        if runs.contains(&output.name) {
            fills.insert(output.name.clone(), Value::NA);
            continue;
        }
        let no_fill = || FrameError::NoFill(output.name.clone());
        let is_from_elsewhere = base.is_some_and(|base| optional.contains(base));
        let (names, decision) = found.as_ref().ok_or_else(no_fill)?;
        let place = names.iter().position(|name| **name == output.name);
        let fill = place.and_then(|place| decision.fills[place].clone());
        let fill = fill.filter(|_| !is_from_elsewhere).ok_or_else(no_fill)?;
        fills.insert(output.name.clone(), fill);
    }
    if let Some(base) = base_frame {
        sparse.extend(base.0.missing.sparse.clone());
        fills.extend(base.0.missing.fills.clone());
    }
    Ok(Missing {
        rows,
        sparse,
        fills,
        optional,
    })
}

/// The roles that number the lists of the frame that a statement extends and that its lines write along too,
/// with the variable. So the frame is read there.
pub(super) fn added_to<E>(statement: &ScheduledStatement<E>) -> impl Iterator<Item = (Name, Name)> {
    let base = statement.extends.as_ref();
    let base = base.and_then(|base| statement.input(base).ok());
    let nested = statement.outputs.iter().flat_map(|output| &output.nested);
    let nested = nested
        .filter(move |(role, _)| base.is_some_and(|base| base.frame.numbered(role).is_some()));
    nested.cloned()
}

/// The nested roles whose places have other numbers than those in the lists: places in a block, read where they
/// have the numbers of the dimension that is cut. They keep those, so that lists that have only some of the
/// places can be read next to them, and so that they can be rows again.
fn numbered(
    statement: &ScheduledStatement,
    coords: &BTreeMap<Name, Coord>,
    missing: &Missing,
) -> BTreeMap<Name, Coord> {
    let base = statement.extends.iter();
    let base = base.filter_map(|base| statement.input(base).ok());
    let mut numbered: BTreeMap<_, _> = base
        .flat_map(|base| base.frame.0.numbered.clone())
        .collect();
    for (role, var) in statement.outputs.iter().flat_map(|output| &output.nested) {
        if coords.get(var) == Some(&Coord::Flat) && !missing.sparse.contains_key(role) {
            numbered.insert(role.clone(), Coord::Flat);
        }
    }
    numbered
}

/// The fields of the input a statement extends.
fn extended(statement: &ScheduledStatement<Expr>) -> Result<Vec<ScheduledField>, FrameError> {
    let Some(name) = &statement.extends else {
        return Ok(vec![]);
    };
    let base = statement.input(name)?;
    let same_rows = base
        .frame
        .top()
        .iter()
        .map(|top| (&top.role, base.var(&top.role)));
    let top = statement.top.iter();
    let top = top.map(|(role, target)| (role, target.var()));
    let vars: BTreeSet<_> = top.clone().filter_map(|(_, var)| var).collect();
    if vars.len() < statement.top.len() || !same_rows.eq(top) {
        return Err(FrameError::NotItsRows(name.clone()));
    }
    Ok(base.frame.fields().to_vec())
}

/// A statement with its schedule erased: an input for each unscheduled frame behind each input.
struct Erased {
    inputs: Vec<Input>,
    /// For each field that can be read: what it is called in the erased statement, its type, and the
    /// variables it varies along.
    fields: ErasedFields,
    /// The targets that are groups.
    groups: Vec<Grouped>,
    /// The variables, over what those that are places in a block mean.
    vars: Vec<(Name, Dimension)>,
    /// For each variable that is a block, the one over its places, which tells which block it is.
    places: BTreeMap<Name, (Name, Grid)>,
}

/// The groups that a statement writes to.
struct Grouped {
    role: Name,
    /// The unscheduled Group.
    groups: Frame,
    /// What has the index field into the groups, at each of the variables it varies along.
    members: Input,
    /// What that index field is called.
    index: Name,
}

impl Grouped {
    fn dimension(&self) -> &Dimension {
        let (_, dimension) = self.groups.only_role().expect("a Group is over one");
        dimension
    }

    fn top(&self) -> TopLevel {
        let key = self.key();
        let key = key.map(|field| {
            let ty = field.value_type().expect("a key is of values").clone();
            (field.name, ty)
        });
        TopLevel {
            role: self.role.clone(),
            dimension: self.dimension().clone(),
            coord: Coord::Key(key.collect()),
        }
    }

    fn key(&self) -> impl Iterator<Item = ScheduledField> {
        let fields = self.groups.fields();
        fields.map(|(name, ty)| ScheduledField {
            name: name.clone(),
            ty: ty.clone(),
            nested: vec![],
            stored: Stored::InKey,
            into: None,
            meaning: self.groups.clone(),
        })
    }
}

impl Erased {
    fn new(statement: &ScheduledStatement<Expr>, within: &Ragged) -> Result<Erased, FrameError> {
        let mut places = BTreeMap::new();
        for (var, blocks) in within {
            let grid = statement.dimension(var)?.grid();
            let grid = grid.expect("only places are ragged so far");
            for block in blocks {
                let of = (var.clone(), grid.clone());
                if places.insert(block.clone(), of).is_some() {
                    return Err(FrameError::PlacesOfOneBlock(block.clone()));
                }
            }
        }
        let mut inputs: Vec<Input> = Vec::new();
        let mut fields = ErasedFields::new();
        // First those that others are read through, or ask with.
        let after = |input: &&ScheduledInput| {
            let of = input.at.values().map(|at| match at {
                ScheduledSubscript::Var(_) => 0,
                ScheduledSubscript::Lookup(_) => 1,
                ScheduledSubscript::Through(_) => 2,
            });
            of.max()
        };
        let mut in_turn: Vec<&ScheduledInput> = statement.inputs.iter().collect();
        in_turn.sort_by_key(after);
        for input in in_turn {
            // What a Lookup in a subscript finds is an index field of one more input.
            let found = match input.lookup() {
                Some(lookup) => {
                    let name = Name::from(format!("{} at", input.name));
                    let (asking, varies) = asked(statement, input, lookup, &inputs, &fields)?;
                    let at = varies
                        .iter()
                        .map(|var| (var.clone(), Subscript::Var(var.clone())));
                    let index = FieldRef::new(&name, FOUND);
                    inputs.push(Input {
                        name,
                        frame: asking,
                        at: at.collect(),
                    });
                    Some((Subscript::Through(index), varies))
                }
                None => None,
            };
            let from = inputs.len();
            // Where each role is read in the erased statement, and the variables it varies along. A
            // field is left out if one of its roles is read through what cannot be read.
            let at: BTreeMap<&Name, (Subscript, BTreeSet<Name>)> = input
                .at
                .iter()
                .filter_map(|(role, at)| {
                    let at = match at {
                        ScheduledSubscript::Var(var) => {
                            (Subscript::Var(var.clone()), [var.clone()].into())
                        }
                        ScheduledSubscript::Through(index) => {
                            let (erased, _, varies) = fields.get(index)?;
                            (Subscript::Through(erased.clone()), varies.clone())
                        }
                        ScheduledSubscript::Lookup(_) => found.clone()?,
                    };
                    Some((role, at))
                })
                .collect();
            for field in input.frame.fields() {
                let roles = input.frame.erased_roles(field);
                let roles = roles.iter().map(|(role, _)| role);
                let found: Option<BTreeMap<Name, Subscript>> = roles
                    .clone()
                    .map(|role| Some((role.clone(), at.get(role)?.0.clone())))
                    .collect();
                let varies = roles.filter_map(|role| Some(at.get(role)?.1.clone()));
                let varies = varies.flatten().collect();
                let Some(at) = found else { continue };
                let known = inputs[from..]
                    .iter()
                    .find(|other| other.frame == field.meaning);
                let name = if let Some(input) = known {
                    input.name.clone()
                } else {
                    let name = Name::from(format!("{} {}", input.name, inputs.len() - from));
                    inputs.push(Input {
                        name: name.clone(),
                        frame: field.meaning.clone(),
                        at: at.clone(),
                    });
                    name
                };
                let erased = (field.field_ref(&name), field.ty.clone(), varies);
                fields.insert(field.field_ref(&input.name), erased);
            }
            if inputs.len() == from
                && let Some(rows) = input.frame.rows()
            {
                let at = at.into_iter();
                inputs.push(Input {
                    name: input.name.clone(),
                    frame: rows.clone(),
                    at: at
                        .filter(|(role, _)| rows.roles().contains_key(*role))
                        .map(|(role, (at, _))| (role.clone(), at))
                        .collect(),
                });
            }
        }
        let mut groups = Vec::new();
        for (role, target) in &statement.top {
            let Target::Group(key) = target else { continue };
            let (names, by): (Vec<_>, Vec<_>) = key.iter().cloned().unzip();
            // The groups have the role of the rows they are made from.
            let (rows, varies) = asking(statement, &by, &names, Some(role), &inputs, &fields)?;
            if varies.len() != 1 {
                return Err(FrameError::NotOneDimension(varies.len()));
            }
            let index = unused_name(&names.iter().collect::<Vec<_>>(), FOUND);
            let (found, members) = rows.group(&names, &index)?;
            let at = varies.iter();
            let at = at.map(|var| (role.clone(), Subscript::Var(var.clone())));
            groups.push(Grouped {
                role: role.clone(),
                groups: found,
                index,
                members: Input {
                    name: format!("{role} group").into(),
                    frame: members,
                    at: at.collect(),
                },
            });
        }
        let vars = statement.vars.iter();
        Ok(Erased {
            inputs,
            fields,
            groups,
            vars: vars
                .map(|(var, over)| (var.clone(), over.flat().clone()))
                .collect(),
            places,
        })
    }

    fn rename(&self, field: &FieldRef) -> Result<FieldRef, FrameError> {
        match self.fields.get(field) {
            Some((erased, ..)) => Ok(erased.clone()),
            None => Err(TypeError::UnknownField(field.clone()).into()),
        }
    }

    fn rename_value(&self, field: &FieldRef) -> Result<FieldRef, FrameError> {
        if let Some((_, FieldType::Index(_), _)) = self.fields.get(field) {
            return Err(FrameError::IndexFieldAsValue(field.clone()));
        }
        self.rename(field)
    }

    fn rename_index(&self, field: &FieldRef) -> Result<FieldRef, FrameError> {
        if let Some((_, FieldType::Value(_), _)) = self.fields.get(field) {
            return Err(FrameError::NotAnIndexField(field.clone()));
        }
        self.rename(field)
    }

    /// The unscheduled Lookup that an output means.
    fn lookup(
        &self,
        statement: &ScheduledStatement<Expr>,
        output: &ScheduledOutput<Expr>,
        lookup: &Lookup,
    ) -> Result<Frame, FrameError> {
        let into = key_in_lists(statement, lookup)?;
        let (asking, names) = self.asking(statement, output, &lookup.at)?;
        asking.lookup(&names, &into, &output.name)
    }

    /// The unscheduled Lookup that an output means, in what contains a value.
    fn interval(
        &self,
        statement: &ScheduledStatement<Expr>,
        output: &ScheduledOutput<Expr>,
        lookup: &Lookup,
    ) -> Result<Frame, FrameError> {
        let into = key_in_lists(statement, lookup)?;
        let [at] = &lookup.at[..] else {
            return Err(FrameError::WrongNumberOfValues);
        };
        let input = statement.input(&at.input)?;
        let (asking, name) = match (&input.frame.kind(), &output.nested[..]) {
            // The points themselves, since nothing else is over each of them.
            (ScheduledKind::Points, [(role, var)]) if statement.top.is_empty() => {
                let points = &input.frame.top()[0];
                if input.var(&points.role) != Some(var) {
                    return Err(FrameError::VariableNotRead(var.clone()));
                }
                let asking = Frame::points_as(role, &points.dimension)?;
                (asking, at.field.clone())
            }
            _ => {
                let (asking, mut names) = self.asking(statement, output, &lookup.at)?;
                (asking, names.remove(0))
            }
        };
        asking.lookup_containing(&name, &into, &output.name)
    }

    /// The unscheduled Lookup that an output means, in the points of a continuous dimension.
    fn point(
        &self,
        statement: &ScheduledStatement<Expr>,
        output: &ScheduledOutput<Expr>,
        locus: &FieldRef,
        genome: &Dimension,
    ) -> Result<Frame, FrameError> {
        if genome.domain().is_none() {
            return Err(FrameError::NoKey(genome.label().to_string()));
        }
        let points = Frame::points(genome)?;
        let (asking, names) = self.asking(statement, output, std::slice::from_ref(locus))?;
        asking.lookup(&names, &points, &output.name)
    }

    /// The frame that has the values of some fields at the variables of an output, and what it calls them.
    fn asking(
        &self,
        statement: &ScheduledStatement<Expr>,
        output: &ScheduledOutput<Expr>,
        at: &[FieldRef],
    ) -> Result<(Frame, Vec<Name>), FrameError> {
        let names = names_asked(at.len(), &output.name);
        let asked = at.iter().zip(&names).map(|(field, name)| ScheduledOutput {
            name: name.clone(),
            nested: output.nested.clone(),
            aggregator: None,
            body: ScheduledBody::Term(Term::value(Expr::Field(field.clone()))),
        });
        let asked: Vec<_> = asked.collect();
        let asking = self.frame(statement, &asked.iter().collect::<Vec<_>>())?;
        Ok((asking, names))
    }

    /// The unscheduled frame that some outputs with the same nested variables mean.
    fn frame(
        &self,
        statement: &ScheduledStatement<Expr>,
        outputs: &[&ScheduledOutput<Expr>],
    ) -> Result<Frame, FrameError> {
        let mut to = BTreeMap::new();
        let vars = statement.top.iter();
        let vars = vars.filter_map(|(role, target)| Some((role, target.along()?)));
        let nested = outputs[0].nested.iter().map(|(role, var)| (role, var));
        let vars = vars.chain(nested);
        let written: BTreeSet<&Name> = vars.clone().map(|(_, var)| var).collect();
        // A block and a place in it are one coordinate.
        let is_told = |var: &Name| {
            let places = self.places.get(var);
            places.is_some_and(|(place, _)| written.contains(place))
        };
        let vars = vars.filter(|(_, var)| !is_told(var));
        let vars = vars.map(|(role, var)| (role, Subscript::Var(var.clone())));
        let groups = self.groups.iter().map(|groups| {
            let group = FieldRef::new(&groups.members.name, &groups.index);
            (&groups.role, Subscript::Through(group))
        });
        let mut through = BTreeMap::new();
        for (role, target) in &statement.top {
            if let Target::Through(index) = target {
                through.insert(role, Subscript::Through(self.rename_index(index)?));
            }
        }
        for (role, at) in vars.chain(groups).chain(through) {
            if to.insert(role.clone(), at).is_some() {
                return Err(FrameError::RepeatedName(role.clone()));
            }
        }
        let mut inputs = self.inputs.clone();
        inputs.extend(self.groups.iter().map(|groups| groups.members.clone()));
        let combines = outputs.iter().any(|output| output.aggregator.is_some());
        // Where there are places of a block, they say which it is.
        let there: BTreeSet<Name> = if combines {
            self.vars.iter().map(|(var, _)| var.clone()).collect()
        } else {
            to.values().flat_map(|at| varies(&inputs, at)).collect()
        };
        let mut told = BTreeMap::new();
        for (block, (place, grid)) in &self.places {
            if there.contains(place) {
                let name = Name::from(format!("block of {place}"));
                let (role, _) = grid.block_of().only_role()?;
                let through = Subscript::Through(FieldRef::new(&name, BLOCK));
                told.insert(block, through.clone());
                let through_grid = |at: &mut Subscript| {
                    let is_block = *at == Subscript::Var(block.clone());
                    if is_block {
                        *at = through.clone();
                    }
                    is_block
                };
                let read = inputs.iter_mut().flat_map(|input| input.at.values_mut());
                let all = read.chain(to.values_mut()).map(through_grid);
                let is_read = all.fold(false, |any, is_block| any | is_block);
                let is_held = outputs.iter().any(|output| match &output.body {
                    ScheduledBody::Index(Subscript::Var(var)) => var == block,
                    _ => false,
                });
                if is_read || is_held {
                    inputs.push(Input {
                        name,
                        frame: grid.block_of().clone(),
                        at: [(role.clone(), Subscript::Var(place.clone()))].into(),
                    });
                }
            }
        }
        // A variable that says which group a value goes to is not reduced, but used.
        let mut kept = BTreeSet::new();
        for at in to.values() {
            kept.extend(varies(&inputs, at));
        }
        let is_kept = |var: &Name| kept.contains(var);
        let mut vars = self.vars.clone();
        vars.retain(|(var, _)| !told.contains_key(var));
        if !combines {
            // Nothing is reduced, so what another output is over is not a variable here.
            vars.retain(|(var, _)| is_kept(var));
            let every = inputs.clone();
            let of_input = |input: &Input| {
                let at = input.at.values();
                at.flat_map(|at| varies(&every, at)).collect::<Vec<_>>()
            };
            inputs.retain(|input| of_input(input).iter().all(is_kept));
        }
        let clauses = vars
            .iter()
            .filter(|(var, _)| !is_kept(var))
            .map(|(var, _)| (var.clone(), Clause::Reduce))
            .collect();
        let read = |field: &FieldRef| Ok(Expr::Field(self.rename_value(field)?));
        let sent = |term: &Term<Expr>| -> Result<Body<Expr>, FrameError> {
            let args = term.args.iter().map(|arg| arg.replace(&read));
            Ok(Body::Term(Term {
                args: args.collect::<Result<_, FrameError>>()?,
                weight: match &term.weight {
                    Some(weight) => Some(weight.replace(&read)?),
                    None => None,
                },
                measure: term.measure.clone(),
            }))
        };
        let count = outputs.iter().map(|output| output.body.branches()).max();
        let of_branch = |i: usize| {
            let value = |output: &&ScheduledOutput<Expr>| {
                Ok(match &output.body {
                    ScheduledBody::Term(term) => sent(term)?,
                    ScheduledBody::Branches(terms) => {
                        let term = terms.get(i).ok_or(FrameError::WrongNumberOfValues)?;
                        sent(term)?
                    }
                    ScheduledBody::Index(at @ Subscript::Var(var)) => {
                        Body::Index(told.get(var).unwrap_or(at).clone())
                    }
                    ScheduledBody::Index(Subscript::Through(field)) => {
                        Body::Index(Subscript::Through(self.rename_index(field)?))
                    }
                    ScheduledBody::Lookup(_)
                    | ScheduledBody::Point(..)
                    | ScheduledBody::Interval(_) => {
                        unreachable!("it is a frame by itself")
                    }
                })
            };
            let values = outputs.iter().map(value);
            values.collect::<Result<Vec<_>, FrameError>>()
        };
        let mut branches = Vec::new();
        for i in 0..count.unwrap_or(1) {
            branches.push(Branch {
                vars: vars.clone(),
                inputs: inputs.clone(),
                clauses: Vec::clone(&clauses),
                values: of_branch(i)?,
                to: to.clone(),
            });
        }
        Frame::index(Statement {
            branches,
            outputs: outputs
                .iter()
                .map(|output| (output.name.clone(), output.aggregator.clone()))
                .collect(),
        })
    }

    /// The statement as written, with a type on every expression.
    fn typed(&self, statement: ScheduledStatement<Expr>) -> Result<ScheduledStatement, FrameError> {
        let mut env = Env::default();
        for (field, (_, ty, varies)) in &self.fields {
            if let FieldType::Value(ty) = ty {
                env.bind(field.clone(), ty.clone(), varies.clone());
            }
        }
        let typed = |term: &Term<Expr>| -> Result<Term, FrameError> {
            let args = term.args.iter().map(|arg| check(arg, &env));
            let weight = term.weight.as_ref().map(|weight| check(weight, &env));
            Ok(Term {
                args: args.collect::<Result<_, _>>()?,
                weight: weight.transpose()?,
                measure: term.measure.clone(),
            })
        };
        let outputs = statement
            .outputs
            .into_iter()
            .map(|output| {
                let body = match output.body {
                    ScheduledBody::Term(term) => ScheduledBody::Term(typed(&term)?),
                    ScheduledBody::Branches(terms) => {
                        let terms = terms.iter().map(typed);
                        ScheduledBody::Branches(terms.collect::<Result<_, _>>()?)
                    }
                    ScheduledBody::Point(locus, genome) => ScheduledBody::Point(locus, genome),
                    ScheduledBody::Index(subscript) => ScheduledBody::Index(subscript),
                    ScheduledBody::Lookup(lookup) => ScheduledBody::Lookup(lookup),
                    ScheduledBody::Interval(lookup) => ScheduledBody::Interval(lookup),
                };
                Ok(ScheduledOutput {
                    name: output.name,
                    nested: output.nested,
                    aggregator: output.aggregator,
                    body,
                })
            })
            .collect::<Result<_, FrameError>>()?;
        Ok(ScheduledStatement {
            extends: statement.extends,
            vars: statement.vars,
            inputs: statement.inputs,
            top: statement.top,
            outputs,
        })
    }
}

/// The variables that a subscript of an unscheduled statement with these inputs varies along.
fn varies(inputs: &[Input], at: &Subscript) -> BTreeSet<Name> {
    match at {
        Subscript::Var(var) => [var.clone()].into(),
        Subscript::Through(field) => {
            let input = inputs.iter().find(|input| input.name == field.input);
            let at = input.into_iter().flat_map(|input| input.at.values());
            at.flat_map(|at| varies(inputs, at)).collect()
        }
    }
}

/// The index field of the frame that means a Lookup in a subscript, or a group unless its key has the name.
const FOUND: &str = "at";

/// What the fields that are asked for are called in the frame that means a Lookup, which also has this
/// index field.
fn names_asked(count: usize, index: &Name) -> Vec<Name> {
    let name = |i| unused_name(&[index], &format!("key_{i}"));
    (0..count).map(name).collect()
}

fn copy_of(field: FieldRef) -> Body<Expr> {
    Body::Term(Term::value(Expr::Field(field)))
}

/// The same for the key of a small frame, which is held in lists.
fn key_in_lists(
    statement: &ScheduledStatement<Expr>,
    lookup: &Lookup,
) -> Result<Frame, FrameError> {
    held_key(statement, lookup, |input, held| {
        let ([], [(role, over)]) = (input.frame.top(), &held.nested[..]) else {
            return None;
        };
        (!input.at.contains_key(role)).then_some((role, over))
    })
}

/// The unscheduled frame that has the key of a Lookup, each field under its name in the key, whatever
/// it was called. `over` gives the one role of a field of it, or nothing if that field cannot be one.
fn held_key(
    statement: &ScheduledStatement<Expr>,
    lookup: &Lookup,
    over: impl for<'a> Fn(&'a ScheduledInput, &'a ScheduledField) -> Option<(&'a Name, &'a Dimension)>,
) -> Result<Frame, FrameError> {
    let mut into: Option<(&Name, &Dimension)> = None;
    let mut inputs = Vec::new();
    let mut values = Vec::new();
    for (i, field) in lookup.key.iter().enumerate() {
        let held = statement.field(field)?;
        let role = over(statement.input(&field.input)?, held);
        let (role, over) = role.ok_or_else(|| FrameError::NotAKey(field.clone()))?;
        let (_, dimension) = *into.get_or_insert((role, over));
        if dimension != over {
            return Err(FrameError::NotAKey(field.clone()));
        }
        let name = i.to_string();
        values.push(copy_of(FieldRef::new(&name, &field.field)));
        inputs.push(Input {
            name: name.into(),
            frame: held.meaning.clone(),
            at: [(role.clone(), Subscript::Var(THIS.into()))].into(),
        });
    }
    let Some((role, over)) = into else {
        return Err(FrameError::NoKey("a lookup".into()));
    };
    let names = inputs[0].frame.key_names().iter();
    let names: Vec<_> = names.map(|name| (name.clone(), None)).collect();
    Frame::index(Statement {
        branches: vec![Branch {
            vars: vec![(THIS.into(), over.clone())],
            inputs,
            clauses: vec![],
            values,
            to: [(role.clone(), Subscript::Var(THIS.into()))].into(),
        }],
        outputs: names,
    })
}

type ErasedFields = BTreeMap<FieldRef, (FieldRef, FieldType, BTreeSet<Name>)>;

/// The unscheduled Lookup that a subscript of an input means, over the variables that what it asks for
/// varies along. Those are its roles.
fn asked(
    statement: &ScheduledStatement<Expr>,
    input: &ScheduledInput,
    lookup: &Lookup,
    inputs: &[Input],
    fields: &ErasedFields,
) -> Result<(Frame, BTreeSet<Name>), FrameError> {
    let into = held_key(statement, lookup, |of, held| {
        let ([top], []) = (of.frame.top(), &held.nested[..]) else {
            return None;
        };
        let finds = matches!(input.at.get(&top.role), Some(ScheduledSubscript::Lookup(_)));
        (of.name == input.name && finds).then_some((&top.role, &top.dimension))
    })?;
    let names = names_asked(lookup.at.len(), &FOUND.into());
    let (asking, varies) = asking(statement, &lookup.at, &names, None, inputs, fields)?;
    Ok((asking.lookup(&names, &into, FOUND)?, varies))
}

/// The unscheduled frame that has some values of the inputs, under these names, over the variables that
/// they vary along. Those are its roles, unless there is one and it is given another name.
fn asking(
    statement: &ScheduledStatement<Expr>,
    asked: &[FieldRef],
    names: &[Name],
    role: Option<&Name>,
    inputs: &[Input],
    fields: &ErasedFields,
) -> Result<(Frame, BTreeSet<Name>), FrameError> {
    let mut varies: BTreeSet<Name> = BTreeSet::new();
    let mut used: Vec<Input> = Vec::new();
    let mut values = Vec::new();
    for field in asked {
        let unknown = || FrameError::Type(TypeError::UnknownField(field.clone()));
        let (erased, ty, along) = fields.get(field).ok_or_else(unknown)?;
        if let FieldType::Index(_) = ty {
            return Err(FrameError::IndexFieldAsValue(field.clone()));
        }
        varies.extend(along.iter().cloned());
        if !used.iter().any(|input| input.name == erased.input) {
            let mut inputs = inputs.iter();
            let input = inputs.find(|input| input.name == erased.input);
            used.push(input.expect("a field that was erased is of one").clone());
        }
        values.push(copy_of(erased.clone()));
    }
    let vars = varies.iter();
    let vars = vars.map(|var| Ok((var.clone(), statement.dimension(var)?.flat().clone())));
    let asking = Frame::index(Statement {
        branches: vec![Branch {
            vars: vars.collect::<Result<_, FrameError>>()?,
            inputs: used,
            clauses: vec![],
            values,
            to: varies
                .iter()
                .map(|var| (role.unwrap_or(var).clone(), Subscript::Var(var.clone())))
                .collect(),
        }],
        outputs: names.iter().map(|name| (name.clone(), None)).collect(),
    })?;
    Ok((asking, varies))
}

impl PartialEq for Scheduled {
    fn eq(&self, other: &Scheduled) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Scheduled {}

impl Hash for Scheduled {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

/// What a scheduled program asks for.
#[derive(Clone)]
pub enum ScheduledAction {
    /// Return every field of a frame, in the order of its top-level variables.
    Collect(Scheduled),
}

impl ScheduledAction {
    /// Every frame the action needs, each once, after the frames it is made from and what makes its
    /// dimensions. This is the order in which they are printed.
    pub fn frames(&self) -> Vec<&Scheduled> {
        fn visit<'a>(
            frame: &'a Scheduled,
            tiles: &[&'a Scheduled],
            frames: &mut Vec<&'a Scheduled>,
        ) {
            if frames.contains(&frame) {
                return;
            }
            if let ScheduledKind::Blocks(grid) = frame.kind() {
                let has_blocks = |top: &TopLevel| top.dimension == *grid.blocks();
                let mut tiles_of = tiles.iter();
                if let Some(cut) = tiles_of.find(|tiles| tiles.top().iter().any(has_blocks)) {
                    visit(cut, tiles, frames);
                }
            }
            for input in frame.inputs() {
                visit(input, tiles, frames);
            }
            frames.push(frame);
        }
        let ScheduledAction::Collect(frame) = self;
        let mut every = Vec::new();
        visit(frame, &[], &mut every);
        every.retain(|frame| matches!(frame.kind(), ScheduledKind::Tiles(_)));
        let mut frames = Vec::new();
        visit(frame, &every, &mut frames);
        frames
    }

    /// Whether every run gives the same results. Blocks that are cut as the rows arrive are not a dimension of
    /// a result, unless with the places in them, where the two mean a coordinate that does not depend on it.
    pub fn check(&self) -> Result<(), FrameError> {
        let ScheduledAction::Collect(frame) = self;
        for field in frame.fields() {
            let roles = frame.erased_roles(field);
            let counted = roles.into_iter().find(|(_, over)| over.is_counted());
            if let Some((role, _)) = counted {
                return Err(FrameError::DependsOnRun(role));
            }
            if matches!(&field.ty, FieldType::Index(ty) if ty.into.is_counted()) {
                return Err(FrameError::DependsOnRun(field.name.clone()));
            }
        }
        Ok(())
    }

    /// The action with its schedule erased, which [`model::eval`](crate::model::eval) evaluates.
    pub fn meaning(&self) -> Result<Action, FrameError> {
        self.check()?;
        let ScheduledAction::Collect(frame) = self;
        let fields: Vec<&ScheduledField> = frame.fields().iter().collect();
        let Some(first) = fields.first() else {
            return Err(FrameError::NoFields);
        };
        if fields.iter().any(|field| field.nested != first.nested) {
            return Err(FrameError::FieldsDiffer);
        }
        let roles = frame.erased_roles(first).into_iter();
        let via = roles.map(|(role, dimension)| (role, Via::Itself(dimension)));
        let via: Vec<(Name, Via)> = via.collect();
        Ok(Action::Collect(gather(&first.meaning, &fields, &via)?))
    }
}

impl fmt::Debug for ScheduledAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}
