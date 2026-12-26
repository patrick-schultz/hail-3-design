//! `product MT THREADS`: the genetic relatedness matrix, as loops over the Parquet files.
//!
//! Each thread takes a file at a time, and adds the products of its rows to a tile of its own. The product is
//! the one that the plan uses, so the difference is all that is around it.

#![allow(clippy::unwrap_used, reason = "a benchmark, over data it generated")]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use arrow::array::{Array, AsArray, RecordBatch};
use arrow::datatypes::Int32Type;
use datafusion::parquet::arrow::ProjectionMask;
use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use hail_core::tiles::{add_half_gram, mirror};

const REPEATS: usize = 5;

/// The calls of a file, which has a list on each row.
fn read(path: &Path) -> RecordBatch {
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
    let schema = reader.parquet_schema();
    let mut columns = schema.root_schema().get_fields().iter();
    let calls = columns.position(|column| column.name() == "GT").unwrap();
    let mask = ProjectionMask::roots(schema, [calls]);
    let rows = usize::try_from(reader.metadata().file_metadata().num_rows()).unwrap();
    let reader = reader.with_projection(mask).with_batch_size(rows);
    reader.build().unwrap().next().unwrap().unwrap()
}

/// The sums of the products of some files, half of them, and the number of rows.
struct Partial {
    cells: Vec<f64>,
    rows: usize,
    /// The seconds spent on reading, on standardizing and on multiplying.
    parts: [f64; 3],
}

impl Partial {
    fn add(&mut self, path: &Path) {
        let start = Instant::now();
        let batch = read(path);
        let lists = batch.column(0).as_list::<i32>();
        self.parts[0] += start.elapsed().as_secs_f64();

        let start = Instant::now();
        let mut z = Vec::with_capacity(lists.values().len());
        let mut rows = 0;
        for calls in lists.iter() {
            let calls = calls.unwrap();
            let calls = calls.as_primitive::<Int32Type>();
            // 0/0, 0/1 and 1/1 are 4, 12 and 20.
            let n_alt = |call: i32| f64::from(call >> 3);
            let sum: f64 = calls.iter().flatten().map(n_alt).sum();
            let called = (calls.len() - calls.null_count()) as f64;
            if sum == 0.0 || sum == 2.0 * called {
                continue;
            }
            let mean = sum / called;
            let sd = (mean * (2.0 - mean)).sqrt();
            z.extend(
                calls
                    .iter()
                    .map(|call| call.map_or(0.0, |call| (n_alt(call) - mean) / sd)),
            );
            rows += 1;
        }
        self.parts[1] += start.elapsed().as_secs_f64();

        let start = Instant::now();
        add_half_gram(&mut self.cells, &z, rows);
        self.rows += rows;
        self.parts[2] += start.elapsed().as_secs_f64();
    }
}

fn run(files: &[PathBuf], samples: usize, threads: usize) -> (Vec<f64>, [f64; 5]) {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut partial = Partial {
            cells: vec![0.0; samples * samples],
            rows: 0,
            parts: [0.0; 3],
        };
        while let Some(path) = files.get(next.fetch_add(1, Relaxed)) {
            partial.add(path);
        }
        partial
    };
    let partials: Vec<Partial> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });

    let start = Instant::now();
    let rows: usize = partials.iter().map(|partial| partial.rows).sum();
    let mut parts = [0.0; 5];
    for partial in &partials {
        parts
            .iter_mut()
            .zip(partial.parts)
            .for_each(|(to, part)| *to += part);
    }
    let mut partials = partials.into_iter();
    let mut cells = partials.next().unwrap().cells;
    for partial in partials {
        cells
            .iter_mut()
            .zip(partial.cells)
            .for_each(|(to, cell)| *to += cell);
    }
    parts[3] = start.elapsed().as_secs_f64();
    let start = Instant::now();
    mirror(&mut cells, samples);
    cells.iter_mut().for_each(|cell| *cell /= rows as f64 / 2.0);
    parts[4] = start.elapsed().as_secs_f64();
    (cells, parts)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let threads: usize = args[2].parse().unwrap();
    let entries = fs::read_dir(Path::new(&args[1]).join("row")).unwrap();
    let mut files: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    files.sort();
    let samples = read(&files[0]).column(0).as_list::<i32>().value_length(0);
    let samples = usize::try_from(samples).unwrap();

    let mut runs = vec![];
    for _ in 0..REPEATS {
        let start = Instant::now();
        let (cells, parts) = run(&files, samples, threads);
        runs.push((start.elapsed().as_secs_f64(), parts, cells[samples]));
    }
    runs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (median, [read, standardize, multiply, add, finish], check) = runs[REPEATS / 2];
    println!(
        "loop  {threads:>2} median {median:.3} min {:.3} max {:.3} (read {read:.3}, standardize {standardize:.3}, multiply {multiply:.3} s of all threads, then add {add:.3}, finish {finish:.3} s, check {check:.12})",
        runs[0].0,
        runs[REPEATS - 1].0,
    );
}
