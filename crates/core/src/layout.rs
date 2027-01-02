//! What is stored where: the layout of a stored or scheduled frame, and its Arrow schema.
//!
//! A field has a value at every combination of its coordinates. Its layout says which of those are stored, and
//! what the others read as (`docs/topics/layouts.html`). It is written with two brackets, `GT[r, cb][c]`. The
//! variables in the first are columns of the relation, and those in the second are places inside the value on a
//! row. These are the layouts in use:
//!
//! ```text
//! entries    [row]                {DP[col]}                        dense, a list for each row
//!            [st, cb]             {z[r, c]}                        dense, a tile for each pair of blocks
//! calls      [strip, col]         {DP[sparse r : row] fill NA}     the variants that have one, by their numbers
//! reference  [strip, col]         {DP[sparse p : run] fill NA}     stretches of the genome, by their two ends
//! rows       [strip]              {AF[r : row]}                    the rows of a strip, next to its calls
//! a small frame  []               {mean_dp[col]}                   one row, which is a value in the plans that read it
//! ```
//!
//! What is missing can be a whole row, which [`Rows`] says, or a place in a [`Level::Sparse`] list. The fields of a
//! frame share both, because they are columns of one relation, but each has its own fill: where no call is stored,
//! its depth reads as `NA`, and whether it is there as false. So [`StoredField::fill`] is there exactly if something
//! can be missing.
//!
//! A layout is of the relation that a scan returns. How a file holds it is known to `storage` alone. A layout does
//! not say that a variable is over blocks or over the places in one, either. Its [`Dimension`] does.
//!
//! A layout changes what a query costs, and never its result. That is a law of the suites that compare a plan with
//! the model, which knows no layouts.
//!
//! Not built yet: a sparse variable next to another nested one, and dictionaries.

use std::collections::BTreeSet;

use arrow::datatypes::{Field, Schema};

use crate::frames::Dimension;
use crate::types::{HailType, Name, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The first bracket: columns of the relation, outer to inner.
    pub top: Vec<(Name, Coord)>,
    pub rows: Rows,
    pub fields: Vec<StoredField>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredField {
    pub name: Name,
    /// The type of one value, inside the lists that the nested variables make.
    pub value: HailType,
    /// The second bracket, outer to inner. Fields of one frame can differ in it.
    pub nested: Vec<(Name, Level)>,
    /// What the field reads as where nothing is stored, or `None` if everything is.
    pub fill: Option<Value>,
    pub stored: Stored,
}

/// Whether every combination of the top-level coordinates has a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rows {
    Every,
    Some,
}

/// How a top-level coordinate is stored, and nothing about what its dimension is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Coord {
    /// The coordinate's place in its dimension's order.
    Position,
    /// The number it had in a dimension it was filtered from. The numbers are in order, with gaps.
    Kept,
    /// The values of these fields, which are its unique key, with a column for each.
    Key(Vec<(Name, HailType)>),
    /// The number that a place in a block has in the dimension that is cut into blocks. The place itself
    /// would be a [`Coord::Position`].
    Flat,
    /// A stretch of a continuous dimension with one value for each field: its first locus, and the first
    /// one after it. It is the last coordinate.
    Run,
}

/// The names that the two ends of a run have in its columns.
pub const RUN: [&str; 2] = ["lo", "hi"];

impl Coord {
    /// The columns that hold the coordinate of a role. Sorted by them, the rows are in its order, with
    /// `NA` last.
    pub fn columns(&self, role: &Name) -> Vec<(Name, HailType)> {
        match self {
            Coord::Position | Coord::Kept | Coord::Flat => {
                vec![(role.clone(), COORDINATE)]
            }
            Coord::Run => RUN
                .map(|end| (key_column(role, &end.into()), HailType::Int32))
                .to_vec(),
            Coord::Key(key) => {
                let columns = key.iter();
                columns
                    .map(|(field, ty)| (key_column(role, field), ty.clone()))
                    .collect()
            }
        }
    }
}

/// The column that holds one field of the key that a role's coordinate is, or one end of a run. The field itself can be
/// carried under the same name, so this one has a space in it.
pub fn key_column(role: &Name, field: &Name) -> Name {
    format!("{role} {field}").into()
}

/// How the places of a nested variable are stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Level {
    /// A value at every place there is, which for places in a block are those of the block on the row.
    Dense,
    /// A value at some of them, which are stored in lists of their own, in order. The fields of a frame have
    /// values at the same ones, so they share those lists.
    Sparse(Coord),
    /// A value at every place, with a list of the coordinates that the places have, which the fields share too.
    /// The rows of a strip are in lists like this, next to entries that are [`Level::Sparse`].
    Numbered(Coord),
}

impl Level {
    /// How the coordinates are stored that are in a list next to those of the fields.
    pub fn listed(&self) -> Option<&Coord> {
        match self {
            Level::Dense => None,
            Level::Sparse(coord) | Level::Numbered(coord) => Some(coord),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stored {
    Column,
    /// The same value wherever something is stored, so it takes no column. `present` is true for every call there
    /// is, and reads as false elsewhere.
    Constant(Value),
    /// The same as the last top-level coordinate, as the index field of a filter is, so it takes no column.
    Coordinate,
    /// The field with this name of the key that is the top-level coordinate, so it takes no column.
    InKey,
}

impl Layout {
    /// The columns of the relation that come first, which hold the coordinates.
    pub fn coordinates(&self) -> Vec<(Name, HailType)> {
        let top = self.top.iter();
        top.flat_map(|(role, coord)| coord.columns(role)).collect()
    }

    /// The nested variables that have only some of their places, each once, and how those are stored.
    pub fn sparse(&self) -> Vec<(&Name, &Coord)> {
        let mut listed = self.listed();
        listed.retain(|(_, level)| matches!(level, Level::Sparse(_)));
        let coords = listed.into_iter();
        coords
            .filter_map(|(role, level)| Some((role, level.listed()?)))
            .collect()
    }

    /// The nested variables whose coordinates are in lists of their own, each once.
    pub fn listed(&self) -> Vec<(&Name, &Level)> {
        let mut listed: Vec<(&Name, &Level)> = Vec::new();
        for (role, level) in self.fields.iter().flat_map(|field| &field.nested) {
            if level.listed().is_some() && listed.iter().all(|(other, _)| *other != role) {
                listed.push((role, level));
            }
        }
        listed
    }

    /// The columns that come after the coordinates, which are lists of the coordinates that the places of nested
    /// variables have. The type is that of one of them.
    pub fn places(&self) -> Vec<(Name, HailType)> {
        let listed = self.listed().into_iter();
        let listed = listed.filter_map(|(role, level)| Some(level.listed()?.columns(role)));
        listed.flatten().collect()
    }

    /// The same frame with a row for each place in the lists of a sparse variable.
    #[must_use]
    pub fn unnested(&self) -> Layout {
        let sparse = self.sparse().into_iter();
        let sparse = sparse.map(|(role, coord)| (role.clone(), coord.clone()));
        let sparse: Vec<(Name, Coord)> = sparse.collect();
        let mut fields = self.fields.clone();
        for field in &mut fields {
            field
                .nested
                .retain(|(_, level)| !matches!(level, Level::Sparse(_)));
        }
        Layout {
            rows: match sparse.is_empty() {
                true => self.rows,
                false => Rows::Some,
            },
            top: self.top.iter().cloned().chain(sparse).collect(),
            fields,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    #[error("the name {0} is used twice")]
    RepeatedName(Name),
    #[error("not everything is stored, and {0} does not say what it then reads as")]
    NoFill(Name),
    #[error("{0} is stored as runs, and is not the last coordinate")]
    RunNotLast(Name),
    #[error(
        "the lists over {0} have only some places, and it is not the only nested variable of {1}"
    )]
    SparseNotAlone(Name, Name),
    #[error("fields have different places of {0}")]
    TwoLevels(Name),
    #[error("{0} has a fill, and everything is stored")]
    UnusedFill(Name),
    #[error("{value} is not a value of {field}, which has type {ty}")]
    WrongType {
        field: Name,
        ty: HailType,
        value: String,
    },
}

/// What a coordinate is stored as, in a column of its own or in an index field.
pub const COORDINATE: HailType = HailType::Int64;

/// What an index field is stored as. A coordinate of a continuous dimension is its locus.
pub fn index_values(into: &Dimension) -> HailType {
    match into.domain() {
        Some(_) => HailType::Int32,
        None => COORDINATE,
    }
}

/// Whether this is a layout that the design allows. That a block is a top-level variable, and outside its places,
/// is checked by `frames`, which knows the dimensions.
pub fn validate(layout: &Layout) -> Result<(), LayoutError> {
    let mut columns = BTreeSet::new();
    let listed = layout.listed();
    let names = layout.top.iter().map(|(name, _)| name);
    let names = names.chain(listed.iter().map(|(name, _)| *name));
    for name in names.chain(layout.fields.iter().map(|field| &field.name)) {
        if !columns.insert(name) {
            return Err(LayoutError::RepeatedName(name.clone()));
        }
    }
    let before_last = layout.top.iter().rev().skip(1);
    if let Some((role, _)) = before_last
        .into_iter()
        .find(|(_, coord)| *coord == Coord::Run)
    {
        return Err(LayoutError::RunNotLast(role.clone()));
    }
    for field in &layout.fields {
        let mut variables: BTreeSet<&Name> = layout.top.iter().map(|(name, _)| name).collect();
        for (name, _) in &field.nested {
            if !variables.insert(name) {
                return Err(LayoutError::RepeatedName(name.clone()));
            }
        }
        let mut is_whole = layout.rows == Rows::Every;
        for (role, level) in &field.nested {
            let known = listed.iter().find(|(name, _)| *name == role);
            match (level, known) {
                (Level::Dense, None) => {}
                (Level::Sparse(_), _) if field.nested.len() > 1 => {
                    let (role, field) = (role.clone(), field.name.clone());
                    return Err(LayoutError::SparseNotAlone(role, field));
                }
                (level, Some((_, known))) if level == *known => {
                    is_whole &= !matches!(level, Level::Sparse(_));
                }
                _ => return Err(LayoutError::TwoLevels(role.clone())),
            }
        }
        match (is_whole, &field.fill) {
            (false, None) => return Err(LayoutError::NoFill(field.name.clone())),
            (true, Some(_)) => return Err(LayoutError::UnusedFill(field.name.clone())),
            _ => {}
        }
        let constant = match &field.stored {
            Stored::Column | Stored::Coordinate | Stored::InKey => None,
            Stored::Constant(value) => Some(value),
        };
        for value in field.fill.iter().chain(constant) {
            if !value.has_type(&field.value) {
                return Err(LayoutError::WrongType {
                    field: field.name.clone(),
                    ty: field.value.clone(),
                    value: value.to_string(),
                });
            }
        }
    }
    Ok(())
}

/// The relation of a frame with this layout: the coordinates, the lists of those that places have, and the fields.
/// It does not hold the fills, or whether rows can be missing.
pub fn schema(layout: &Layout) -> Schema {
    let coordinates = layout.top.iter().flat_map(|(role, coord)| {
        let is_key = matches!(coord, Coord::Key(_));
        let columns = coord.columns(role).into_iter();
        columns.map(move |(name, ty)| Field::new(name.as_ref(), ty.arrow(), is_key))
    });
    let places = layout.places().into_iter();
    let places =
        places.map(|(name, ty)| Field::new(name.as_ref(), HailType::array(ty).arrow(), false));
    let columns = layout
        .fields
        .iter()
        .filter(|field| field.stored == Stored::Column)
        .map(|field| {
            let ty = field
                .nested
                .iter()
                .fold(field.value.clone(), |ty, _| HailType::array(ty));
            Field::new(field.name.as_ref(), ty.arrow(), true)
        });
    Schema::new(coordinates.chain(places).chain(columns).collect::<Vec<_>>())
}
