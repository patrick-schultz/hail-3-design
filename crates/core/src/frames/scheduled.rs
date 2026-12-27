//! Scheduled frames, which say how each statement is run.
//!
//! A scheduled frame is one relation. Its top-level variables, in the first bracket, are columns, and
//! a field can have nested variables, in the second bracket, which are places in the value on a row.
//! So it can hold fields of several unscheduled frames, and each of its fields knows which one it
//! means. Building a scheduled frame builds those too: that is what checks its types, and what
//! [`ScheduledAction::meaning`] gives the model to evaluate.
//!
//! Not built yet: missing rows, with `else` and `for every`, except those that a Lookup does not find;
//! loop orders; blocks, but for strips and stored tiles, and boxes; joins through an index field, but for those to a tile;
//! several branches that are not over the same variables; writing through an index field, but to a group
//! or out of a block.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use super::{
    Action, Body, Branch, Clause, Dimension, DimensionKind, FieldType, Frame, FrameError,
    FrameKind, Input, Key, Statement, Subscript, THIS, Term,
};
use crate::expr::{Env, Expr, FieldRef, TypeError, TypedExpr, check};
use crate::layout::{Coord, Layout, Level, Rows, Stored, StoredField, index_values};
use crate::types::{HailType, Name, Value, key_order};

/// One relation. Two are equal if they are the same node.
#[derive(Clone)]
pub struct Scheduled(Arc<Node>);

#[derive(Clone)]
struct Node {
    top: Vec<TopLevel>,
    fields: Vec<ScheduledField>,
    kind: ScheduledKind,
    materialized: bool,
    /// How many tasks add up what it reduces, if that is not one for each partition.
    tasks: Option<usize>,
    /// An unscheduled frame over the top-level dimensions, for when no field is one of its own.
    rows: Option<Frame>,
}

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
    /// The nested roles whose lists have the places of one block, which a top-level variable is.
    in_block: Vec<Name>,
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
    Compact {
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

/// Some fields of a frame that is stored in strips, with a column for each coordinate. The first is the
/// number of the strip, which is a [`Coord::Block`]. Where a row is missing, a field reads as its fill.
#[derive(Clone, Debug)]
pub struct ReadStrips {
    pub frame: Frame,
    pub fields: Vec<Name>,
    /// How the whole frame is stored.
    pub layout: Layout,
    /// How many coordinates each role has. A continuous dimension has none that are listed.
    pub counts: BTreeMap<Name, usize>,
    /// The first strip of each partition but the first.
    pub cuts: Vec<usize>,
}

impl ReadStrips {
    /// The dimension that has the strips of a dataset. No unscheduled frame is over it.
    fn dimension(&self) -> Result<Dimension, FrameError> {
        let FrameKind::Read { source, .. } = self.frame.kind() else {
            return Err(FrameError::NotStored);
        };
        let kind = DimensionKind::Discrete {
            key: Key::None,
            ties: false,
        };
        Ok(Dimension::read(source, "strips of the genome", kind))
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
    /// At the coordinates in an index field of another input.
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
    /// To the coordinate that an index field holds. No two are the same, so nothing is combined.
    Through(FieldRef),
}

impl Target {
    pub fn var(&self) -> Option<&Name> {
        match self {
            Target::Var(var) => Some(var),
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
            ScheduledBody::Index(_) | ScheduledBody::Point(..) | ScheduledBody::Lookup(_) => &[],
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
    /// The roles the field varies along. A block is not one, as the coordinates in it say which it is.
    fn roles<'a>(&'a self, top: &'a [TopLevel]) -> impl Iterator<Item = (&'a Name, &'a Dimension)> {
        let top = top.iter().filter(|top| top.coord != Coord::Block);
        let top = top.map(|top| (&top.role, &top.dimension));
        top.chain(
            self.nested
                .iter()
                .map(|(role, dimension)| (role, dimension)),
        )
    }

    /// The type of one value, if the field is not an index field.
    pub fn value_type(&self) -> Option<&HailType> {
        match &self.ty {
            FieldType::Value(ty) => Some(ty),
            FieldType::Index(_) => None,
        }
    }

    fn level(&self, role: &Name) -> Level {
        if self.in_block.contains(role) {
            Level::InBlock
        } else {
            Level::Dense
        }
    }

    fn field_ref(&self, input: &str) -> FieldRef {
        FieldRef::new(input, &self.name)
    }
}

impl Scheduled {
    /// Read stored frames that have the same rows, with `top` as their top-level roles.
    pub fn read(top: &[&str], parts: Vec<ReadPart>) -> Result<Scheduled, FrameError> {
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
            fields.extend(read_part(&top, part)?);
        }
        let over_rows = |part: &&ReadPart| part.nested.is_empty();
        let rows = parts.iter().find(over_rows).map(|part| part.frame.clone());
        Scheduled::new(top, fields, rows, ScheduledKind::Read { parts, cuts: None })
    }

    /// Read a frame that is stored in strips.
    pub fn strips(read: ReadStrips) -> Result<Scheduled, FrameError> {
        let mut top = Vec::new();
        for (role, coord) in &read.layout.top {
            let dimension = match coord {
                Coord::Block => read.dimension()?,
                _ => role_of(&read.frame, role)?.clone(),
            };
            top.push(TopLevel {
                role: role.clone(),
                dimension,
                coord: coord.clone(),
            });
        }
        let is_block = |top: &TopLevel| top.coord == Coord::Block;
        let listed: BTreeSet<_> = top[1..].iter().map(|top| &top.role).collect();
        if !top.first().is_some_and(is_block)
            || top[1..].iter().any(is_block)
            || !listed.into_iter().eq(read.frame.roles().keys())
        {
            return Err(FrameError::NotStored);
        }
        let field = |name: &Name| {
            let stored = read.stored(name)?;
            Ok(ScheduledField {
                name: name.clone(),
                ty: FieldType::Value(stored.value.clone()),
                nested: vec![],
                stored: stored.stored.clone(),
                in_block: vec![],
                into: None,
                meaning: read.frame.clone(),
            })
        };
        let fields = read.fields.iter().map(field);
        let fields = fields.collect::<Result<_, FrameError>>()?;
        let rows = Some(read.frame.clone());
        Scheduled::new(top, fields, rows, ScheduledKind::Strips(read))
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
    pub fn compact(&self, keep: &Expr, index: &str) -> Result<Scheduled, FrameError> {
        let [old] = self.top() else {
            return Err(FrameError::NotOneDimension(self.top().len()));
        };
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
        let kept = gather(rows, &on_rows, &at_rows)?.compact(keep, index)?;
        let kind = ScheduledKind::Compact {
            of: self.clone(),
            keep: typed,
            index: index.into(),
        };
        let coord = match &old.coord {
            Coord::Position | Coord::Kept => Coord::Kept,
            Coord::Key(key) => Coord::Key(key.clone()),
            Coord::Block | Coord::InBlock | Coord::Run => {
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
            in_block: vec![],
            into: Some(old.coord.clone()),
            meaning: kept.clone(),
        });
        let top = TopLevel {
            role: old.role.clone(),
            dimension,
            coord,
        };
        Scheduled::new(vec![top], fields, Some(kept.clone()), kind)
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
            if *cols.get_or_insert(nested) != nested {
                return Err(FrameError::NotEntries(name.clone()));
            }
            let nested = vec![(rows.role.clone(), rows.dimension.clone()), nested.clone()];
            fields.push(ScheduledField {
                in_block: nested.iter().map(|(role, _)| role.clone()).collect(),
                nested,
                stored: Stored::Column,
                ..field.clone()
            });
        }
        let Some((col, _)) = cols else {
            return Err(FrameError::NoFields);
        };
        let blocks = [(strip, &rows.role), (block, col)];
        let blocks = blocks.map(|(role, of)| TopLevel {
            role: role.into(),
            dimension: Dimension::new(
                format!("blocks of {of}").into(),
                DimensionKind::Discrete {
                    key: Key::None,
                    ties: false,
                },
            ),
            coord: Coord::Block,
        });
        let stored = Scheduled::new(blocks.into(), fields, None, ScheduledKind::Tiles(tiles))?;
        Ok(stored.materialize())
    }

    /// The relation a statement computes.
    pub fn statement(statement: ScheduledStatement<Expr>) -> Result<Scheduled, FrameError> {
        let coords = numbering(&statement)?;
        let mut fields = extended(&statement)?;
        let erased = Erased::new(&statement, &coords)?;
        fields.extend(erased.groups.iter().flat_map(Grouped::key));
        // Outputs with the same nested variables are fields of one unscheduled frame. A Lookup is one
        // by itself, and so is a point.
        let mut made: Vec<(&[(Name, Name)], Frame)> = Vec::new();
        let mut targets = statement.top.iter().filter_map(|(_, at)| at.var());
        let keeps_block = targets.any(|var| coords.get(var) == Some(&Coord::Block));
        for output in &statement.outputs {
            let known = made.iter().find(|(nested, _)| *nested == output.nested);
            let meaning = if let ScheduledBody::Lookup(lookup) = &output.body {
                erased.lookup(&statement, output, lookup)?
            } else if let ScheduledBody::Point(locus, genome) = &output.body {
                erased.point(&statement, output, locus, genome)?
            } else if let Some((_, frame)) = known {
                frame.clone()
            } else {
                let same = |other: &&ScheduledOutput<Expr>| {
                    let is_alone = matches!(
                        other.body,
                        ScheduledBody::Lookup(_) | ScheduledBody::Point(..)
                    );
                    other.nested == output.nested && !is_alone
                };
                let together: Vec<_> = statement.outputs.iter().filter(same).collect();
                let frame = erased.frame(&statement, &together)?;
                made.push((&output.nested, frame.clone()));
                frame
            };
            let nested = output.nested.iter();
            let into = held(&statement, &output.body, &coords);
            if let Some(Coord::Key(_)) = into {
                return Err(FrameError::HoldsAKey(output.name.clone()));
            }
            let in_block = output.nested.iter().find(|(_, var)| {
                let is_packed = output.aggregator.is_none() && statement.is_top(var);
                coords.get(var) == Some(&Coord::InBlock) || (is_packed && keeps_block)
            });
            fields.push(ScheduledField {
                name: output.name.clone(),
                ty: meaning
                    .field(&output.name)
                    .expect("every output is a field")
                    .clone(),
                nested: nested
                    .map(|(role, _)| (role.clone(), meaning.roles()[role].clone()))
                    .collect(),
                stored: Stored::Column,
                in_block: in_block.map(|(role, _)| role.clone()).into_iter().collect(),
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
        let statement = erased.typed(statement)?;
        Scheduled::new(top, fields, rows, ScheduledKind::Statement(statement))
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

    fn new(
        top: Vec<TopLevel>,
        fields: Vec<ScheduledField>,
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
        Ok(Scheduled(Arc::new(Node {
            top,
            fields,
            kind,
            materialized: false,
            tasks: None,
            rows,
        })))
    }

    /// An unscheduled frame over the first bracket, which lists the rows.
    pub(crate) fn rows(&self) -> Option<&Frame> {
        let mut fields = self.fields().iter();
        let on_rows = fields.find(|field| field.nested.is_empty());
        on_rows.map(|field| &field.meaning).or(self.0.rows.as_ref())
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

    /// Whether the frames that read this one have it as a value in their plans.
    pub fn is_value(&self) -> bool {
        self.is_materialized() && self.top().is_empty()
    }

    /// The columns of the relation.
    pub fn layout(&self) -> Layout {
        if let ScheduledKind::Strips(ReadStrips { fields, layout, .. }) = self.kind() {
            let field = |name: &Name| layout.fields.iter().find(|field| field.name == *name);
            return Layout {
                fields: fields.iter().filter_map(field).cloned().collect(),
                ..layout.clone()
            };
        }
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
                .map(|(role, _)| (role.clone(), field.level(role)))
                .collect(),
            fill: None,
            stored: field.stored.clone(),
        });
        Layout {
            top: top.collect(),
            rows: Rows::Every,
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
            ScheduledKind::Strips(_) => vec![],
            ScheduledKind::Compact { of, .. }
            | ScheduledKind::Sort { of, .. }
            | ScheduledKind::Tiles(Tiles { of, .. }) => vec![of],
            ScheduledKind::Statement(statement) => {
                statement.inputs.iter().map(|input| &input.frame).collect()
            }
        }
    }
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
    if let Some(role) = part
        .frame
        .roles()
        .keys()
        .find(|role| !via.iter().any(|(given, _)| given == *role))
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
                in_block: vec![],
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
            FieldType::Value(_) => Body::Term(Term {
                args: vec![Expr::Field(field.field_ref(&input))],
                weight: None,
            }),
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

    /// Whether a variable is a column of an input.
    fn is_top(&self, var: &Name) -> bool {
        self.inputs.iter().any(|input| {
            let mut top = input.frame.top().iter();
            top.any(|top| input.var(&top.role) == Some(var))
        })
    }

    pub fn dimension(&self, var: &Name) -> Result<&Dimension, FrameError> {
        let found = self.vars.iter().find(|(name, _)| name == var);
        let (_, dimension) = found.ok_or_else(|| FrameError::UnknownVariable(var.clone()))?;
        Ok(dimension)
    }
}

/// How the coordinates of each variable are numbered, which has to be the same in every input.
fn numbering(statement: &ScheduledStatement<Expr>) -> Result<BTreeMap<Name, Coord>, FrameError> {
    let mut coords = BTreeMap::new();
    for input in &statement.inputs {
        for (role, at) in &input.at {
            let top = input.frame.top().iter().find(|top| top.role == *role);
            let mut fields = input.frame.fields().iter();
            let nested = fields.find(|field| field.nested.iter().any(|(nested, _)| nested == role));
            let coord = match (top, nested) {
                (Some(top), _) => top.coord.clone(),
                (None, Some(field)) if field.level(role) == Level::InBlock => Coord::InBlock,
                (None, Some(_)) => Coord::Position,
                (None, None) => {
                    return Err(FrameError::UnknownRole {
                        input: input.name.clone(),
                        role: role.clone(),
                    });
                }
            };
            let (name, known) = match at {
                ScheduledSubscript::Var(var) => {
                    statement.dimension(var)?;
                    let known = coords.entry(var.clone()).or_insert_with(|| coord.clone());
                    (var, known.clone())
                }
                ScheduledSubscript::Through(index) => {
                    let into = statement.field(index)?.into.clone();
                    let into = into.ok_or_else(|| FrameError::NotAnIndexField(index.clone()))?;
                    (&index.field, into)
                }
                // It finds a row by its key, however that is numbered.
                ScheduledSubscript::Lookup(_) => continue,
            };
            if known != coord {
                return Err(FrameError::TwoNumberings(name.clone()));
            }
        }
    }
    Ok(coords)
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
        ScheduledBody::Lookup(_) => Some(Coord::Position),
    }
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
    /// The variables that are blocks.
    blocks: BTreeSet<Name>,
}

/// The groups that a statement writes to.
struct Grouped {
    role: Name,
    /// The unscheduled Group.
    groups: Frame,
    /// What has the index field [`FOUND`] into the groups, at each of the variables it varies along.
    members: Input,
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
            in_block: vec![],
            into: None,
            meaning: self.groups.clone(),
        })
    }
}

impl Erased {
    fn new(
        statement: &ScheduledStatement<Expr>,
        coords: &BTreeMap<Name, Coord>,
    ) -> Result<Erased, FrameError> {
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
                let roles = || field.roles(input.frame.top()).map(|(role, _)| role);
                let found: Option<BTreeMap<Name, Subscript>> = roles()
                    .map(|role| Some((role.clone(), at.get(role)?.0.clone())))
                    .collect();
                let varies = roles().filter_map(|role| Some(at.get(role)?.1.clone()));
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
            let (found, members) = rows.group(&names, FOUND)?;
            let at = varies.iter();
            let at = at.map(|var| (role.clone(), Subscript::Var(var.clone())));
            groups.push(Grouped {
                role: role.clone(),
                groups: found,
                members: Input {
                    name: format!("{role} group").into(),
                    frame: members,
                    at: at.collect(),
                },
            });
        }
        let blocks = coords.iter().filter(|(_, coord)| **coord == Coord::Block);
        Ok(Erased {
            inputs,
            fields,
            groups,
            blocks: blocks.map(|(var, _)| var.clone()).collect(),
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
        let into = held_key(statement, lookup, |input, held| {
            let ([], [(role, over)]) = (input.frame.top(), &held.nested[..]) else {
                return None;
            };
            (!input.at.contains_key(role)).then_some((role, over))
        })?;
        self.located(statement, output, &lookup.at, &into)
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
        self.located(statement, output, std::slice::from_ref(locus), &points)
    }

    /// Where the key of a frame has the values of some fields, at the variables of an output.
    fn located(
        &self,
        statement: &ScheduledStatement<Expr>,
        output: &ScheduledOutput<Expr>,
        at: &[FieldRef],
        into: &Frame,
    ) -> Result<Frame, FrameError> {
        let names = names_asked(at.len());
        let asked = at.iter().zip(&names).map(|(field, name)| ScheduledOutput {
            name: name.clone(),
            nested: output.nested.clone(),
            aggregator: None,
            body: ScheduledBody::Term(Term {
                args: vec![Expr::Field(field.clone())],
                weight: None,
            }),
        });
        let asked: Vec<_> = asked.collect();
        let asking = self.frame(statement, &asked.iter().collect::<Vec<_>>())?;
        asking.lookup(&names, into, &output.name)
    }

    /// The unscheduled frame that some outputs with the same nested variables mean.
    fn frame(
        &self,
        statement: &ScheduledStatement<Expr>,
        outputs: &[&ScheduledOutput<Expr>],
    ) -> Result<Frame, FrameError> {
        let mut to = BTreeMap::new();
        let vars = statement.top.iter();
        let vars = vars.filter_map(|(role, target)| Some((role, target.var()?)));
        let nested = outputs[0].nested.iter().map(|(role, var)| (role, var));
        let vars = vars
            .chain(nested)
            .filter(|(_, var)| !self.blocks.contains(*var))
            .map(|(role, var)| (role, Subscript::Var(var.clone())));
        let groups = self.groups.iter().map(|groups| {
            let group = FieldRef::new(&groups.members.name, FOUND);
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
        // A variable that says which group a value goes to is not reduced, but used.
        let mut kept = BTreeSet::new();
        for at in to.values() {
            kept.extend(varies(&inputs, at));
        }
        let is_kept = |var: &Name| kept.contains(var);
        let mut vars = statement.vars.clone();
        vars.retain(|(var, _)| !self.blocks.contains(var));
        if outputs.iter().all(|output| output.aggregator.is_none()) {
            // Nothing is reduced, so what another output is over is not a variable here.
            vars.retain(|(var, _)| is_kept(var));
            let of_input = |input: &Input| {
                let at = input.at.values();
                at.flat_map(|at| varies(&self.inputs, at))
                    .collect::<Vec<_>>()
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
                    ScheduledBody::Index(Subscript::Var(var)) => {
                        Body::Index(Subscript::Var(var.clone()))
                    }
                    ScheduledBody::Index(Subscript::Through(field)) => {
                        Body::Index(Subscript::Through(self.rename_index(field)?))
                    }
                    ScheduledBody::Lookup(_) | ScheduledBody::Point(..) => {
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

/// The index field of the frame that means a Lookup in a subscript, or a group.
const FOUND: &str = "at";

/// What the fields that are asked for are called in the frame that means a Lookup. No output has a name
/// with a space.
fn names_asked(count: usize) -> Vec<Name> {
    let names = (0..count).map(|i| Name::from(format!("key {i}")));
    names.collect()
}

fn copy_of(field: FieldRef) -> Body<Expr> {
    Body::Term(Term {
        args: vec![Expr::Field(field)],
        weight: None,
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
    let names = names_asked(lookup.at.len());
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
    let vars = vars.map(|var| Ok((var.clone(), statement.dimension(var)?.clone())));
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
    /// Every frame the action needs, each once, and after the frames it is made from.
    pub fn frames(&self) -> Vec<&Scheduled> {
        fn visit<'a>(frame: &'a Scheduled, frames: &mut Vec<&'a Scheduled>) {
            if !frames.contains(&frame) {
                for input in frame.inputs() {
                    visit(input, frames);
                }
                frames.push(frame);
            }
        }
        let ScheduledAction::Collect(frame) = self;
        let mut frames = Vec::new();
        visit(frame, &mut frames);
        frames
    }

    /// The action with its schedule erased, which [`model::eval`](crate::model::eval) evaluates.
    pub fn meaning(&self) -> Result<Action, FrameError> {
        let ScheduledAction::Collect(frame) = self;
        let fields: Vec<&ScheduledField> = frame.fields().iter().collect();
        let Some(first) = fields.first() else {
            return Err(FrameError::NoFields);
        };
        if fields.iter().any(|field| field.nested != first.nested) {
            return Err(FrameError::FieldsDiffer);
        }
        let via: Vec<(Name, Via)> = first
            .roles(frame.top())
            .map(|(role, dimension)| (role.clone(), Via::Itself(dimension.clone())))
            .collect();
        Ok(Action::Collect(gather(&first.meaning, &fields, &via)?))
    }
}

impl fmt::Debug for Scheduled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl fmt::Debug for ScheduledAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}
