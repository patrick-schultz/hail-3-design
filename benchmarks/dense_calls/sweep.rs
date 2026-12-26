//! `sweep VDS THREADS`: the mean depth of each row over dense calls, as loops over the Parquet files.
//!
//! A strip is made dense in Arrow's form, a value and a bit for each cell, row by row, as the plan makes
//! it. The calls and the blocks of a strip are both sorted by sample, so a few samples at a time are made
//! dense column by column, where a block is one stretch of memory, and then turned.

#![allow(clippy::unwrap_used, reason = "a benchmark, over data it generated")]

use std::fs::{self, File};
use std::ops::AddAssign;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use arrow::array::{Array, ArrowPrimitiveType, AsArray, RecordBatch};
use arrow::datatypes::{Int32Type, Int64Type};
use datafusion::parquet::arrow::ProjectionMask;
use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

const REPEATS: usize = 5;
/// The samples that are made dense at a time, which have the bits of one word.
const COLUMNS: usize = 64;
/// No depth is this.
const NONE: i32 = i32::MIN;

/// The seconds that a thread spent on each part.
#[derive(Clone, Copy, Default)]
struct Parts {
    read: f64,
    fill: f64,
    turn: f64,
    mean: f64,
}

impl AddAssign for Parts {
    fn add_assign(&mut self, other: Parts) {
        self.read += other.read;
        self.fill += other.fill;
        self.turn += other.turn;
        self.mean += other.mean;
    }
}

/// The files of one strip.
struct Strip {
    rows: PathBuf,
    calls: PathBuf,
    blocks: PathBuf,
}

/// Some columns of a file, each as one array.
fn read(path: &Path, names: &[&str]) -> RecordBatch {
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
    let schema = reader.parquet_schema();
    let columns = schema.root_schema().get_fields().iter().enumerate();
    let columns = columns.filter(|(_, column)| names.contains(&column.name()));
    let mask = ProjectionMask::roots(schema, columns.map(|(i, _)| i));
    let rows = usize::try_from(reader.metadata().file_metadata().num_rows()).unwrap();
    let reader = reader.with_projection(mask).with_batch_size(rows);
    let batch = reader.build().unwrap().next().unwrap().unwrap();
    assert_eq!(batch.num_rows(), rows);
    batch
}

fn numbers<'a, T: ArrowPrimitiveType>(batch: &'a RecordBatch, name: &str) -> &'a [T::Native] {
    let column = batch.column_by_name(name).unwrap().as_primitive::<T>();
    assert_eq!(column.null_count(), 0);
    column.values()
}

/// The strip that has the rows from `first`, given how many samples there are: the mean of each row.
fn run_strip(strip: &Strip, first: usize, samples: usize, parts: &mut Parts) -> Vec<f64> {
    let start = Instant::now();
    let rows = read(&strip.rows, &["locus"]);
    let calls = read(&strip.calls, &["col", "row", "DP"]);
    let blocks = read(&strip.blocks, &["col", "genome lo", "genome hi", "DP"]);
    parts.read += start.elapsed().as_secs_f64();

    let loci = numbers::<Int32Type>(&rows, "locus");
    let call_cols = numbers::<Int64Type>(&calls, "col");
    let call_rows = numbers::<Int64Type>(&calls, "row");
    let call_depths = numbers::<Int32Type>(&calls, "DP");
    let block_cols = numbers::<Int64Type>(&blocks, "col");
    let starts = numbers::<Int32Type>(&blocks, "genome lo");
    let ends = numbers::<Int32Type>(&blocks, "genome hi");
    let block_depths = numbers::<Int32Type>(&blocks, "DP");

    let height = loci.len();
    let words = samples.div_ceil(COLUMNS);
    let mut values = vec![0_i32; height * samples];
    let mut valid = vec![0_u64; height * words];
    let mut columns = vec![NONE; height * COLUMNS];
    let (mut call, mut block) = (0, 0);
    for word in 0..words {
        let start = Instant::now();
        let from = word * COLUMNS;
        let width = COLUMNS.min(samples - from);
        columns.fill(NONE);
        for (col, column) in (from..from + width).zip(columns.chunks_mut(height)) {
            let mut row = 0;
            while block < block_cols.len() && block_cols[block] as usize == col {
                while row < height && loci[row] < starts[block] {
                    row += 1;
                }
                let covered = row;
                while row < height && loci[row] < ends[block] {
                    row += 1;
                }
                column[covered..row].fill(block_depths[block]);
                block += 1;
            }
            // A call is written over what covers it.
            while call < call_cols.len() && call_cols[call] as usize == col {
                column[call_rows[call] as usize - first] = call_depths[call];
                call += 1;
            }
        }
        parts.fill += start.elapsed().as_secs_f64();

        let start = Instant::now();
        for block in (0..height).step_by(COLUMNS) {
            for row in block..height.min(block + COLUMNS) {
                let to = &mut values[row * samples + from..][..width];
                let mut bits = 0;
                for (i, to) in to.iter_mut().enumerate() {
                    let value = columns[i * height + row];
                    let is_some = value != NONE;
                    *to = if is_some { value } else { 0 };
                    bits |= u64::from(is_some) << i;
                }
                valid[row * words + word] = bits;
            }
        }
        parts.turn += start.elapsed().as_secs_f64();
    }

    let start = Instant::now();
    let rows = values.chunks(samples).zip(valid.chunks(words));
    let means = rows.map(|(values, valid)| {
        let sum: i64 = values.iter().map(|value| i64::from(*value)).sum();
        let count: u32 = valid.iter().map(|word| word.count_ones()).sum();
        sum as f64 / f64::from(count)
    });
    let means = means.collect();
    parts.mean += start.elapsed().as_secs_f64();
    means
}

fn files(directory: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(directory).unwrap();
    let mut files: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    files.sort();
    files
}

fn count(path: &Path) -> usize {
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
    usize::try_from(reader.metadata().file_metadata().num_rows()).unwrap()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = Path::new(&args[1]);
    let threads: usize = args[2].parse().unwrap();
    let samples = files(&path.join("col"))
        .iter()
        .map(|file| count(file))
        .sum();
    let of_frames = files(&path.join("row"))
        .into_iter()
        .zip(files(&path.join("calls")))
        .zip(files(&path.join("reference")));
    let mut first = 0;
    let strips = of_frames.map(|((rows, calls), blocks)| {
        let start = first;
        first += count(&rows);
        let strip = Strip {
            rows,
            calls,
            blocks,
        };
        (strip, start)
    });
    let strips: Vec<_> = strips.collect();

    let mut times = vec![];
    let mut parts = Parts::default();
    let mut check = 0.0;
    for _ in 0..REPEATS {
        let start = Instant::now();
        let next = AtomicUsize::new(0);
        let work = || {
            let (mut parts, mut sum) = (Parts::default(), 0.0);
            while let Some((strip, first)) = strips.get(next.fetch_add(1, Relaxed)) {
                sum += run_strip(strip, *first, samples, &mut parts)
                    .iter()
                    .sum::<f64>();
            }
            (parts, sum)
        };
        let done: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        times.push(start.elapsed().as_secs_f64());
        check = done.iter().map(|(_, sum)| sum).sum();
        done.iter().for_each(|(of_one, _)| parts += *of_one);
    }
    times.sort_by(f64::total_cmp);
    let share = |part: f64| part / REPEATS as f64;
    println!(
        "sweep {threads:>2} median {:.3} min {:.3} max {:.3} (read {:.3}, fill {:.3}, turn {:.3}, mean {:.3} s of all threads, check {check:.6})",
        times[REPEATS / 2],
        times[0],
        times[REPEATS - 1],
        share(parts.read),
        share(parts.fill),
        share(parts.turn),
        share(parts.mean),
    );
}
