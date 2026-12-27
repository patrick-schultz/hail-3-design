//! What is stored where: the layout of a stored or scheduled frame, and its Arrow schema.
//!
//! A layout is written with two brackets, `GT[r, cb][c]`. The variables in the first are columns of
//! the relation, and those in the second are places inside the value on a row.
//!
//! Not built yet: nested coordinates that are not dense, and grids. So a layout says that a variable is
//! a block, and not which coordinates are in it.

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

/// How a top-level coordinate is stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Coord {
    /// The coordinate's place in its dimension's order.
    Position,
    /// The number it had in a dimension it was filtered from. The numbers are in order, with gaps.
    Kept,
    /// The values of these fields, which are its unique key, with a column for each.
    Key(Vec<(Name, HailType)>),
    /// The number of a block that the variables after it are in. They say where a row is without it.
    Block,
    /// The place it has among those of its block that are there. A coordinate in lists is numbered so, if
    /// the block is a column.
    InBlock,
    /// The number that a place in a block has in the dimension that is cut into blocks.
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
            Coord::Position | Coord::Kept | Coord::Block | Coord::InBlock | Coord::Flat => {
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// A value at every place.
    Dense,
    /// A value at every place that is in the block on the row.
    InBlock,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stored {
    Column,
    /// The same value on every row there is, so it takes no column.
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
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    #[error("the name {0} is used twice")]
    RepeatedName(Name),
    #[error("rows can be missing, and {0} does not say what it then reads as")]
    NoFill(Name),
    #[error("{0} is stored as runs, and is not the last coordinate")]
    RunNotLast(Name),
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

pub fn validate(layout: &Layout) -> Result<(), LayoutError> {
    let mut columns = BTreeSet::new();
    let names = layout.top.iter().map(|(name, _)| name);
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
        match (layout.rows, &field.fill) {
            (Rows::Some, None) => return Err(LayoutError::NoFill(field.name.clone())),
            (Rows::Every, Some(_)) => return Err(LayoutError::UnusedFill(field.name.clone())),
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

/// The relation of a frame with this layout. It does not hold the fills, or whether rows can be
/// missing.
pub fn schema(layout: &Layout) -> Schema {
    let coordinates = layout.top.iter().flat_map(|(role, coord)| {
        let is_key = matches!(coord, Coord::Key(_));
        let columns = coord.columns(role).into_iter();
        columns.map(move |(name, ty)| Field::new(name.as_ref(), ty.arrow(), is_key))
    });
    let columns = layout
        .fields
        .iter()
        .filter(|field| field.stored == Stored::Column)
        .map(|field| {
            let ty = field
                .nested
                .iter()
                .fold(field.value.clone(), |ty, (_, level)| match level {
                    Level::Dense | Level::InBlock => HailType::array(ty),
                });
            Field::new(field.name.as_ref(), ty.arrow(), true)
        });
    Schema::new(coordinates.chain(columns).collect::<Vec<_>>())
}
