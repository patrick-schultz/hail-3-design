//! How a dimension is cut into blocks.
//!
//! A grid is an index field from a dimension to its blocks, "block of", which keeps order. So a coordinate
//! is also a pair: a block, and its place among the coordinates of that block. The blocks are a dimension,
//! which can belong to several grids. The places are another, which is ragged in the blocks, and it knows
//! its grid. Only scheduled frames are over places. A schedule and its erasure make all of these.
//! What blocks are for is on `docs/topics/blocks.html`, and the rules for writing them are at
//! `docs/topics/notation.html#grids`.
//!
//! Not built yet: which coordinates are in a block, beyond what a scheduled frame holds; a grid that comes
//! from another one.

use std::sync::Arc;

use super::{
    Clause, Dimension, DimensionKind, DimensionNode, FieldType, Frame, FrameError, FrameKind,
    Header, IndexType, Input, Key, Loop, SourceId, Statement, Subscript, THIS,
};
use crate::types::{HailType, Name};

/// What the index field of [`Grid::block_of`] is called.
pub const BLOCK: &str = "block";

/// What the field of a frame over blocks is called, which has the number of each, from 0.
pub const NUMBER: &str = "i";

/// The index field from a dimension to its blocks.
#[derive(Clone, Debug)]
pub struct Grid {
    block_of: Frame,
}

impl Grid {
    /// The dimension that is a role of `frame`, cut into these blocks. How it is cut is not known here.
    pub fn new(frame: &Frame, role: &Name, blocks: &Dimension) -> Result<Grid, FrameError> {
        let coordinates = coordinates(frame, role)?;
        let (_, block_of) = coordinates.blocks(blocks, BLOCK)?;
        Ok(Grid { block_of })
    }

    /// The frame over the dimension that is cut, whose field [`BLOCK`] is an index field to the blocks.
    pub fn block_of(&self) -> &Frame {
        &self.block_of
    }

    /// The dimension that is cut.
    pub fn flat(&self) -> &Dimension {
        let (_, flat) = self.block_of.only_role().expect("a grid cuts one");
        flat
    }

    /// The frame over the blocks, whose field [`NUMBER`] says how many come before each.
    pub fn numbers(&self) -> &Frame {
        match self.block_of.kind() {
            FrameKind::BlockOf { into, .. } => into,
            _ => unreachable!("a grid is an index field"),
        }
    }

    pub fn blocks(&self) -> &Dimension {
        match self.block_of.field(BLOCK) {
            Some(FieldType::Index(to)) => &to.into,
            _ => unreachable!("a grid is an index field"),
        }
    }
}

/// A frame over one role of this one, with the coordinates it has.
fn coordinates(frame: &Frame, role: &Name) -> Result<Frame, FrameError> {
    let dimension = frame.roles().get(role);
    let dimension = dimension.ok_or_else(|| FrameError::UnknownRole {
        input: THIS.into(),
        role: role.clone(),
    })?;
    if dimension.domain().is_some() {
        return Frame::points(dimension);
    }
    if frame.roles().len() == 1 {
        return Ok(frame.clone());
    }
    let roles = frame.roles().iter();
    let others = roles.clone().filter(|(other, _)| *other != role);
    // Nothing is listed along a continuous dimension.
    if let Some((_, points)) = others.clone().find(|(_, other)| other.domain().is_some()) {
        return Err(FrameError::AtEachPoint(points.label().clone()));
    }
    let here = |role: &Name| (role.clone(), Subscript::Var(role.clone()));
    let over = Loop {
        vars: roles
            .map(|(role, dimension)| (role.clone(), dimension.clone()))
            .collect(),
        inputs: vec![Input {
            name: THIS.into(),
            frame: frame.clone(),
            at: frame.roles().keys().map(here).collect(),
        }],
        clauses: others
            .map(|(role, _)| (role.clone(), Clause::Reduce))
            .collect(),
        to: [here(role)].into(),
    };
    Frame::index(Statement::over(over, vec![]))
}

impl Dimension {
    /// New blocks, which are the same for every run.
    pub fn blocks(label: &str) -> Dimension {
        Dimension::new(label.into(), unkeyed())
    }

    /// New blocks that are cut as the rows arrive, so where each one ends depends on the run. What is over
    /// them has other values in another run, and cannot be a result.
    pub fn counted(label: &str) -> Dimension {
        Dimension(Arc::new(DimensionNode {
            counted: true,
            ..DimensionNode::new(label.into(), unkeyed())
        }))
    }

    /// The places in the blocks of a grid. Those of a continuous dimension are its points, which are not
    /// numbered again. They are a new dimension, unless a dataset stores the grid under some name.
    pub fn places(grid: Grid, stored: Option<(&SourceId, &str)>) -> Dimension {
        let flat = grid.flat();
        let kind = match flat.kind() {
            DimensionKind::Continuous { domain } => DimensionKind::Continuous {
                domain: domain.clone(),
            },
            DimensionKind::Discrete { .. } => unkeyed(),
        };
        let node = DimensionNode::new(flat.label().clone(), kind);
        Dimension(Arc::new(DimensionNode {
            stored: stored.map(|(source, name)| (source.clone(), name.into())),
            grid: Some(grid),
            ..node
        }))
    }

    /// The grid that these are the places of, if they are places in a block.
    pub fn grid(&self) -> Option<&Grid> {
        self.0.grid.as_ref()
    }

    /// The dimension that the grid cuts, or this one if these are not places in a block.
    pub fn flat(&self) -> &Dimension {
        self.grid().map_or(self, Grid::flat)
    }

    /// Whether these are blocks that depend on the run.
    pub fn is_counted(&self) -> bool {
        self.0.counted
    }
}

fn unkeyed() -> DimensionKind {
    DimensionKind::Discrete {
        key: Key::None,
        ties: false,
    }
}

impl Frame {
    /// The blocks that this frame's dimension is cut into, which is a frame with their numbers, and this one
    /// with an index field called `index` to the block of each coordinate. A later coordinate is never in
    /// an earlier block, and a block can have none. Which are in each is not known here. Blocks that depend
    /// on the run have no numbers.
    ///
    /// Only a schedule and its erasure call it.
    pub fn blocks(&self, into: &Dimension, index: &str) -> Result<(Frame, Frame), FrameError> {
        let (role, _) = self.only_role()?;
        let kind = FrameKind::Blocks { of: self.clone() };
        let number = (NUMBER.into(), FieldType::Value(HailType::Int64));
        let fields = if into.is_counted() {
            vec![]
        } else {
            vec![number]
        };
        let blocks = Frame::new(Header::alone(role, into.clone()), fields, kind)?;
        let to = IndexType {
            into: into.clone(),
            one_to_one: false,
            onto: false,
            keeps_order: true,
            never_na: true,
        };
        let mut fields = self.0.fields.clone();
        fields.push((index.into(), FieldType::Index(to)));
        let kind = FrameKind::BlockOf {
            of: self.clone(),
            into: blocks.clone(),
            index: index.into(),
        };
        let members = Frame::new(self.0.header.clone(), fields, kind)?;
        Ok((blocks, members))
    }
}
