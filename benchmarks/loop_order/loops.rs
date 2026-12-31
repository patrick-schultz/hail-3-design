//! The work as loops: for each sample the count, the sum and the sum of squares of the depths that count, of all
//! rows or of those where enough entries do.

use std::ops::Range;

use arrow::array::{Array, AsArray, Int32Array, RecordBatch};
use arrow::datatypes::{Int32Type, Int64Type};

use super::{BLOCK, CALLED, DEPTH, Entries};

struct State {
    counts: Vec<i64>,
    sums: Vec<f64>,
    squares: Vec<f64>,
}

impl State {
    fn new(samples: usize) -> State {
        State {
            counts: vec![0; samples],
            sums: vec![0.0; samples],
            squares: vec![0.0; samples],
        }
    }

    /// Add the depths at `at`, which are of the samples from `first`.
    fn add(&mut self, depths: &Int32Array, at: Range<usize>, first: usize) {
        let samples = first..first + at.len();
        let counts = self.counts[samples.clone()].chunks_mut(64);
        let sums = self.sums[samples.clone()].chunks_mut(64);
        let squares = self.squares[samples].chunks_mut(64);
        let values = depths.values()[at.clone()].chunks(64);
        let words = words(depths, at);
        for ((((counts, sums), squares), values), word) in
            counts.zip(sums).zip(squares).zip(values).zip(words)
        {
            let states = counts.iter_mut().zip(sums).zip(squares);
            for (i, (((count, sum), square), &depth)) in states.zip(values).enumerate() {
                let counted = i64::from(depth >= DEPTH) & (word >> i & 1) as i64;
                let depth = f64::from(depth) * counted as f64;
                *count += counted;
                *sum += depth;
                *square += depth * depth;
            }
        }
    }

    fn check(&self) -> f64 {
        let means = self.counts.iter().zip(&self.sums).zip(&self.squares);
        let means = means.map(|((count, sum), square)| (sum + square) / *count as f64);
        means.sum::<f64>() / self.counts.len() as f64
    }
}

/// Which entries are defined, 64 at a time.
fn words(values: &Int32Array, at: Range<usize>) -> impl Iterator<Item = u64> {
    let nulls = values.nulls().unwrap().inner().slice(at.start, at.len());
    let chunks = nulls.bit_chunks().iter_padded().collect::<Vec<_>>();
    chunks.into_iter()
}

/// How many alternate alleles the entries that count have, and how many of them there are.
fn alleles(calls: &Int32Array, depths: &Int32Array, at: Range<usize>) -> [i64; 2] {
    let (mut alternate, mut counted) = (0, 0);
    let values = calls.values()[at.clone()].chunks(64);
    let values = values.zip(depths.values()[at.clone()].chunks(64));
    for ((calls, depths), word) in values.zip(words(depths, at)) {
        for (i, (call, depth)) in calls.iter().zip(depths).enumerate() {
            let counts = i32::from(*depth >= DEPTH) & (word >> i & 1) as i32;
            alternate += i64::from((call >> 3) * counts);
            counted += i64::from(counts);
        }
    }
    [alternate, counted]
}

fn field<'a>(batch: &'a RecordBatch, name: &str) -> &'a Int32Array {
    let lists = batch.column_by_name(name).unwrap().as_list::<i32>();
    lists.values().as_primitive::<Int32Type>()
}

fn keeps([_, counted]: [i64; 2], samples: usize) -> bool {
    counted as f64 > CALLED * samples as f64
}

/// Run this on every thread, which is given its number. They all give the same.
fn on(threads: usize, work: impl Fn(usize) -> State + Sync) -> f64 {
    std::thread::scope(|scope| {
        let work = &work;
        let threads: Vec<_> = (0..threads)
            .map(|i| scope.spawn(move || work(i).check()))
            .collect();
        let checks = threads.into_iter().map(|thread| thread.join().unwrap());
        checks.reduce(f64::max).unwrap()
    })
}

/// Rows of all samples, `together` at a time. If that is more than one, the samples of these are gone through in
/// blocks.
pub fn full(entries: &Entries, threads: usize, with_rows: bool, together: usize) -> f64 {
    let samples = entries.samples;
    on(threads, |thread| {
        let mut state = State::new(samples);
        let mut alternates = 0;
        let batches = &entries.batches;
        for i in 0..batches.len() {
            let batch = &batches[(i + thread * batches.len() / threads) % batches.len()];
            let [calls, depths] = ["GT", "DP"].map(|name| field(batch, name));
            for first in (0..batch.num_rows()).step_by(together) {
                let rows = first..batch.num_rows().min(first + together);
                let mut kept = Vec::with_capacity(together);
                for row in rows {
                    let at = row * samples..(row + 1) * samples;
                    if with_rows {
                        let found = alleles(calls, depths, at);
                        alternates += found[0];
                        if !keeps(found, samples) {
                            continue;
                        }
                    }
                    kept.push(row);
                }
                let width = if together > 1 { BLOCK } else { samples };
                for col in (0..samples).step_by(width) {
                    let width = width.min(samples - col);
                    for row in &kept {
                        let at = row * samples + col;
                        state.add(depths, at..at + width, col);
                    }
                }
            }
        }
        std::hint::black_box(alternates);
        state
    })
}

/// Blocks of samples, and the rows of each. What is kept of a row is known only after all its blocks, so the
/// entries are gone through twice.
pub fn blocked(entries: &Entries, threads: usize, with_rows: bool) -> f64 {
    on(threads, |thread| {
        let mut state = State::new(entries.samples);
        let mut found = vec![[0_i64; 2]; entries.rows];
        let batches = &entries.batches;
        for pass in [0, 1] {
            if pass == 0 && !with_rows {
                continue;
            }
            for i in 0..batches.len() {
                let batch = &batches[(i + thread * batches.len() / threads) % batches.len()];
                let [calls, depths] = ["GT", "DP"].map(|name| field(batch, name));
                let of = |name: &str| batch.column_by_name(name).unwrap();
                let [blocks, rows] =
                    ["block", "row"].map(|name| of(name).as_primitive::<Int64Type>());
                let col = blocks.value(0) as usize * entries.width;
                let width = entries.width.min(entries.samples - col);
                for (i, row) in rows.values().iter().enumerate() {
                    let at = i * width..(i + 1) * width;
                    let of_row = &mut found[*row as usize];
                    if pass == 0 {
                        let [alternate, counted] = alleles(calls, depths, at);
                        of_row[0] += alternate;
                        of_row[1] += counted;
                    } else if !with_rows || keeps(*of_row, entries.samples) {
                        state.add(depths, at, col);
                    }
                }
            }
        }
        std::hint::black_box(&found);
        state
    })
}
