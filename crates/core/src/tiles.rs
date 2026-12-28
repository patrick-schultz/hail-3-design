//! Arithmetic on dense matrices, for the states that are one. A matrix is a slice of its cells, row by row.
//!
//! The library that does it is chosen here, and nothing else names it. One product uses every thread that
//! the process may multiply with.
//!
//! Not built yet: a tile as a value of its own; every kernel but the product of a transpose; tile
//! references and the loader.

use faer::linalg::matmul::{matmul, triangular};
use faer::{Accum, MatMut, MatRef, Par};
use triangular::BlockStructure::{Rectangular, TriangularLower};

/// The environment variable that says how many threads a process multiplies with. Without it, that is one
/// for each core.
pub const THREADS: &str = "RAYON_NUM_THREADS";

/// How many threads this process multiplies with.
pub fn threads() -> usize {
    Par::rayon(0).degree()
}

/// Two square blocks of this side are in the processor's cache together.
const BLOCK: usize = 64;

/// What the library is told, to use all of them.
///
/// It gives each thread one piece of the product, and all wait for the last. The pieces of half a
/// product are not equal, and cores may not be either, so there are more pieces than threads.
fn every_thread() -> Par {
    const PIECES: usize = 8;
    match threads() {
        1 => Par::Seq,
        threads => Par::rayon(PIECES * threads),
    }
}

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
    matmul(to, Accum::Add, x.transpose(), y, 1.0, every_thread());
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
        every_thread(),
    );
}

/// The transpose of a matrix with this many columns.
pub fn transpose(cells: &[f64], cols: usize) -> Vec<f64> {
    let rows = cells.len().checked_div(cols).unwrap_or(0);
    let mut turned = vec![0.0; cells.len()];
    // Blocks as in `mirror`.
    for first in (0..rows).step_by(BLOCK) {
        for left in (0..cols).step_by(BLOCK) {
            for row in first..rows.min(first + BLOCK) {
                for col in left..cols.min(left + BLOCK) {
                    turned[col * rows + row] = cells[row * cols + col];
                }
            }
        }
    }
    turned
}

/// Copy the cells below the diagonal of a square matrix to those above it.
pub fn mirror(cells: &mut [f64], side: usize) {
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
