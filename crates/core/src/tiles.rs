//! Arithmetic on dense matrices, for the states that are one. A matrix is a slice of its cells, row by row.
//!
//! The library that does it is chosen here, and nothing else names it.
//!
//! Not built yet: a tile as a value of its own; every kernel but the product of a transpose; tile
//! references and the loader.

use faer::linalg::matmul::{matmul, triangular};
use faer::{Accum, MatMut, MatRef, Par};
use triangular::BlockStructure::{Rectangular, TriangularLower};

/// `to += xᵀ y`, where `x` and `y` have this many rows.
///
/// # Panics
///
/// If the sizes do not agree.
pub fn add_gram(to: &mut [f64], x: &[f64], y: &[f64], rows: usize) {
    if to.is_empty() || rows == 0 {
        return;
    }
    let [x, y] = [x, y].map(|cells| MatRef::from_row_major_slice(cells, rows, cells.len() / rows));
    let to = MatMut::from_row_major_slice_mut(to, x.ncols(), y.ncols());
    matmul(to, Accum::Add, x.transpose(), y, 1.0, Par::Seq);
}

/// The same for `xᵀ x`, but only the cells on the diagonal and below it.
///
/// # Panics
///
/// If the sizes do not agree.
pub fn add_half_gram(to: &mut [f64], x: &[f64], rows: usize) {
    if to.is_empty() || rows == 0 {
        return;
    }
    let cols = x.len() / rows;
    let x = MatRef::from_row_major_slice(x, rows, cols);
    let to = MatMut::from_row_major_slice_mut(to, cols, cols);
    triangular::matmul(
        to,
        TriangularLower,
        Accum::Add,
        x.transpose(),
        Rectangular,
        x,
        Rectangular,
        1.0,
        Par::Seq,
    );
}

/// Copy the cells below the diagonal of a square matrix to those above it.
pub fn mirror(cells: &mut [f64], side: usize) {
    // Two blocks of this side are in the processor's cache together.
    const BLOCK: usize = 64;
    for first in (0..side).step_by(BLOCK) {
        for left in (0..=first).step_by(BLOCK) {
            for row in first..side.min(first + BLOCK) {
                for col in left..row.min(left + BLOCK) {
                    cells[col * side + row] = cells[row * side + col];
                }
            }
        }
    }
}
