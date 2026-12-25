//! `plain_loop DATASET THREADS`: the pipelines of `pipelines.py` as loops over the Parquet files.

#![allow(clippy::unwrap_used, reason = "a benchmark, over data it generated")]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use arrow::array::{Array, AsArray, Int32Array, RecordBatch};
use arrow::datatypes::Int32Type;
use datafusion::parquet::arrow::ProjectionMask;
use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

const COLS: usize = 4000;
const REPEATS: usize = 5;

/// What a thread has so far: a sum and a count for each column, or a call rate for each row.
struct State {
    sums: Vec<i64>,
    counts: Vec<i64>,
    rates: Vec<f64>,
    reading: Duration,
}

impl State {
    fn new() -> Self {
        State {
            sums: vec![0; COLS],
            counts: vec![0; COLS],
            rates: vec![],
            reading: Duration::ZERO,
        }
    }

    fn add_row(&mut self, entries: &Int32Array, row: usize) {
        let values = &entries.values()[row * COLS..][..COLS];
        let counts = &mut self.counts;
        let Some(nulls) = entries.nulls() else {
            for ((sum, count), value) in self.sums.iter_mut().zip(counts).zip(values) {
                *sum += i64::from(*value);
                *count += 1;
            }
            return;
        };
        let defined = nulls.inner().slice(row * COLS, COLS);
        let words = defined.bit_chunks();
        let groups = self.sums.chunks_mut(64).zip(counts.chunks_mut(64));
        for (word, ((sums, counts), values)) in
            words.iter_padded().zip(groups.zip(values.chunks(64)))
        {
            for (i, ((sum, count), value)) in sums.iter_mut().zip(counts).zip(values).enumerate() {
                let defined = (word >> i & 1) as i64;
                *sum += i64::from(*value) * defined;
                *count += defined;
            }
        }
    }
}

fn call_rate(calls: &Int32Array, row: usize) -> f64 {
    let missing = calls
        .nulls()
        .map_or(0, |nulls| nulls.slice(row * COLS, COLS).null_count());
    (COLS - missing) as f64 / COLS as f64
}

fn field<'a>(batch: &'a RecordBatch, name: &str) -> &'a Int32Array {
    let lists = batch.column_by_name(name).unwrap().as_list::<i32>();
    lists.values().as_primitive::<Int32Type>()
}

/// A pipeline: its name, the entry fields it reads, and what it does with a row of a batch.
type Pipeline = (
    &'static str,
    &'static [&'static str],
    fn(&mut State, &RecordBatch, usize),
);

const PIPELINES: [Pipeline; 3] = [
    ("call_rate", &["GT"], |state, batch, row| {
        state.rates.push(call_rate(field(batch, "GT"), row));
    }),
    ("mean_depth", &["DP"], |state, batch, row| {
        state.add_row(field(batch, "DP"), row);
    }),
    ("filtered_depth", &["GT", "DP"], |state, batch, row| {
        if call_rate(field(batch, "GT"), row) > 0.95 {
            state.add_row(field(batch, "DP"), row);
        }
    }),
];

fn run_file(state: &mut State, path: &Path, (_, fields, step): Pipeline) {
    let start = Instant::now();
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
    let schema = reader.parquet_schema();
    let columns = schema.root_schema().get_fields().iter().enumerate();
    let read = columns.filter(|(_, column)| fields.contains(&column.name()));
    let mask = ProjectionMask::roots(schema, read.map(|(i, _)| i));
    let reader = reader.with_projection(mask).with_batch_size(128);
    let mut batches = reader.build().unwrap();
    state.reading += start.elapsed();
    loop {
        let start = Instant::now();
        let batch = batches.next();
        state.reading += start.elapsed();
        let Some(batch) = batch else { return };
        let batch = batch.unwrap();
        for row in 0..batch.num_rows() {
            step(state, &batch, row);
        }
    }
}

fn run(files: &[PathBuf], threads: usize, pipeline: Pipeline) -> Vec<State> {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut state = State::new();
        while let Some(path) = files.get(next.fetch_add(1, Relaxed)) {
            run_file(&mut state, path, pipeline);
        }
        state
    };
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let threads: usize = args[2].parse().unwrap();
    let entries = fs::read_dir(Path::new(&args[1]).join("row")).unwrap();
    let mut files: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    files.sort();
    for pipeline in PIPELINES {
        let mut times = vec![];
        let mut reading = 0.0;
        // Printed, so that it can be compared with the others and the work is not optimized away.
        let mut check = 0.0;
        for _ in 0..REPEATS {
            let start = Instant::now();
            let states = run(&files, threads, pipeline);
            times.push(start.elapsed().as_secs_f64());
            reading = states.iter().map(|s| s.reading.as_secs_f64()).sum();
            let rates = states.iter().flat_map(|s| &s.rates).sum::<f64>();
            let sum: i64 = states.iter().map(|s| s.sums[0]).sum();
            let count: i64 = states.iter().map(|s| s.counts[0]).sum();
            check = if count == 0 {
                rates
            } else {
                sum as f64 / count as f64
            };
        }
        times.sort_by(f64::total_cmp);
        println!(
            "loop  {threads:2} {:15} median {:.3} min {:.3} max {:.3} (reading {:.0}%, check {check})",
            pipeline.0,
            times[REPEATS / 2],
            times[0],
            times[REPEATS - 1],
            100.0 * reading / threads as f64 / times[REPEATS - 1],
        );
    }
}
