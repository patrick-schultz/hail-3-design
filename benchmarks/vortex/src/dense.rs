//! A dense matrix table: written as whole rows, and as a row for each block of samples.

use std::path::Path;
use std::sync::Arc;

use arrow::array::{ArrayRef, Float64Array, Int32Array, Int64Array, ListArray, RecordBatch};
use arrow::buffer::{NullBuffer, OffsetBuffer};
use arrow::datatypes::{Field, Schema};

use crate::Random;
use crate::files::{FORMS, write};

/// The samples in a column block.
pub const BLOCK: usize = 500;
/// The rows of a file, which are one row group of Parquet, as in the prototype.
pub const ROWS: usize = 4096;

/// One file's entries, row by row.
struct Entries {
    fields: Vec<(&'static str, Vec<i32>, Vec<bool>)>,
    af: Vec<f64>,
}

fn entries(random: &mut Random, samples: usize) -> Entries {
    let cells = ROWS * samples;
    let mut af = Vec::with_capacity(ROWS);
    let [mut gt, mut dp, mut gq] = [0; 3].map(|_| Vec::with_capacity(cells));
    let mut called = Vec::with_capacity(cells);
    for _ in 0..ROWS {
        // As many between 0.01% and 0.1% as between 1% and 10%.
        let frequency = 1e-4 * 5000_f64.powf(random.unit());
        let rate = [
            0.90, 0.97, 0.97, 0.97, 0.995, 0.995, 0.995, 0.995, 0.995, 0.995,
        ][random.below(10) as usize];
        af.push(frequency);
        for _ in 0..samples {
            let alleles =
                i32::from(random.unit() < frequency) + i32::from(random.unit() < frequency);
            // About as a Poisson of 30 is, and a quality that follows from it.
            let spread: f64 = (0..4).map(|_| random.unit() - 0.5).sum();
            let depth = (30.0 + spread * 9.5) as i32;
            gt.push(alleles << 3 | 4);
            dp.push(depth);
            gq.push((depth * 3 + random.below(31) - 15).clamp(0, 99));
            called.push(random.unit() < rate);
        }
    }
    Entries {
        fields: vec![
            ("GT", gt, called.clone()),
            ("DP", dp, called.clone()),
            ("GQ", gq, called),
        ],
        af,
    }
}

fn batch(columns: Vec<(&str, bool, ArrayRef)>) -> RecordBatch {
    let fields = columns.iter();
    let fields =
        fields.map(|(name, na, column)| Field::new(*name, column.data_type().clone(), *na));
    let schema = Schema::new(fields.collect::<Vec<_>>());
    let columns = columns.into_iter().map(|(_, _, column)| column).collect();
    RecordBatch::try_new(Arc::new(schema), columns).unwrap()
}

fn lists(values: Vec<i32>, valid: Vec<bool>, length: usize) -> ArrayRef {
    let offsets = OffsetBuffer::from_lengths(std::iter::repeat_n(length, values.len() / length));
    let values = Int32Array::new(values.into(), Some(NullBuffer::from(valid)));
    let field = Field::new_list_field(values.data_type().clone(), true);
    Arc::new(ListArray::new(
        field.into(),
        offsets,
        Arc::new(values),
        None,
    ))
}

use arrow::array::Array;

/// The side of a tile, and the tiles in a file.
const TILE: usize = 512;
const TILES: usize = 32;

/// Tiles of a product, each one value: numbers of every size, with no pattern to compress.
fn tiles(i: usize) -> RecordBatch {
    let random = &mut Random(i as u64 + 100);
    let values = (0..TILES * TILE * TILE).map(|_| random.unit() * 2.0 - 1.0);
    let values = Float64Array::from_iter_values(values);
    let offsets = OffsetBuffer::from_lengths(std::iter::repeat_n(TILE * TILE, TILES));
    let field = Field::new_list_field(values.data_type().clone(), false);
    let tiles = ListArray::new(field.into(), offsets, Arc::new(values), None);
    let rows = Int64Array::from_iter_values((i * TILES) as i64..((i + 1) * TILES) as i64);
    batch(vec![
        ("row", false, Arc::new(rows)),
        ("tile", false, Arc::new(tiles)),
    ])
}

pub async fn generate(dir: &Path, samples: usize, files: usize) {
    for i in 0..files {
        let entries = entries(&mut Random(i as u64 + 1), samples);
        let rows = (i * ROWS) as i64..((i + 1) * ROWS) as i64;
        let loci = rows.clone().map(|row| (row * 100) as i32);
        let mut whole: Vec<(&str, bool, ArrayRef)> = vec![
            (
                "row",
                false,
                Arc::new(Int64Array::from_iter_values(rows.clone())),
            ),
            ("locus", false, Arc::new(Int32Array::from_iter_values(loci))),
            ("af", false, Arc::new(Float64Array::from(entries.af))),
        ];
        // In the order of the block, so that a block is one stretch of the file.
        let blocks = samples.div_ceil(BLOCK);
        let of_block = (0..blocks as i64).flat_map(|block| std::iter::repeat_n(block, ROWS));
        let of_row = (0..blocks).flat_map(|_| rows.clone());
        let mut blocked: Vec<(&str, bool, ArrayRef)> = vec![
            (
                "block",
                false,
                Arc::new(Int64Array::from_iter_values(of_block)),
            ),
            ("row", false, Arc::new(Int64Array::from_iter_values(of_row))),
        ];
        for (name, values, valid) in entries.fields {
            let order = || {
                let cells = |(block, row): (usize, usize)| {
                    let start = row * samples + block * BLOCK;
                    start..start + BLOCK
                };
                (0..blocks)
                    .flat_map(|b| (0..ROWS).map(move |r| (b, r)))
                    .flat_map(cells)
            };
            let moved = order().map(|at| values[at]).collect();
            let moved_valid = order().map(|at| valid[at]).collect();
            blocked.push((name, false, lists(moved, moved_valid, BLOCK)));
            whole.push((name, false, lists(values, valid, samples)));
        }
        let (whole, blocked) = (batch(whole), batch(blocked));
        for form in FORMS {
            // About a quarter of a million entries in each piece of a Vortex file.
            write(
                &dir.join("whole").join(form.name()),
                i,
                form,
                &whole,
                ROWS,
                64,
            )
            .await;
            write(
                &dir.join("blocks").join(form.name()),
                i,
                form,
                &blocked,
                ROWS,
                512,
            )
            .await;
            write(
                &dir.join("tiles").join(form.name()),
                i,
                form,
                &tiles(i),
                1,
                1,
            )
            .await;
        }
    }
}
