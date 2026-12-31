//! Two orders to go through dense entries: a row for each variant, or a row for each variant and block of
//! 4,096 samples.
//!
//! `loop_order orders SAMPLES THREADS [NAME]` times loops and hand-written plans in both orders, or only those
//! with this in their name.
//! `loop_order boxes SAMPLES` times the plan in one thread, with the rows cut into more and more parts.
//! `loop_order decode SAMPLES` times reading the same entries from Parquet.
//!
//! The entries are in memory. Every thread is a task of its own that goes through all of them, starting at another
//! place. So more threads do more work, and the time says how much they are in each other's way. Their results are
//! not merged; what that costs is what `boxes` measures.

#![allow(clippy::unwrap_used, reason = "a benchmark, over data it generated")]

mod loops;
mod plans;

use std::fs::File;
use std::sync::Arc;
use std::time::Instant;

use arrow::array::{Array, ArrayRef, Int32Array, Int64Array, ListArray, RecordBatch};
use arrow::buffer::{NullBuffer, OffsetBuffer};
use arrow::datatypes::{Field, Schema};
use datafusion::parquet::arrow::ArrowWriter;
use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use datafusion::parquet::basic::{Compression, ZstdLevel};
use datafusion::parquet::file::properties::WriterProperties;

/// The samples in a block.
const BLOCK: usize = 4096;
/// The cells of the data, about.
const CELLS: usize = 200_000_000;
const REPEATS: usize = 3;
/// The least depth of an entry that counts, and the least part of a row that has to count.
const DEPTH: i32 = 10;
const CALLED: f64 = 0.93;

/// Rows of a variant and a block, in the order of the blocks. In the full-width order there is one block.
struct Entries {
    samples: usize,
    rows: usize,
    /// The samples in a block, of which the last can have fewer.
    width: usize,
    batches: Vec<RecordBatch>,
}

/// `splitmix64`.
fn random(seed: u64) -> u64 {
    let mut z = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// `GT` as Hail packs it, `DP`, and whether there is an entry. It depends on the cell alone, so both orders have
/// the same data.
fn cell(row: usize, col: usize) -> (i32, i32, bool) {
    let of_row = random(row as u64);
    let unit = |bits: u64| (bits & 0xFFFF) as f64 / 65536.0;
    let frequency = unit(of_row).powi(4) * 0.5;
    let called = [0.90, 0.97, 0.995, 0.995][(of_row >> 32) as usize % 4];
    let bits = random(((row as u64) << 32) | col as u64);
    let alternate = |shift: u32| i32::from(unit(bits >> shift) < frequency);
    // About 30, and hardly ever below 10.
    let depth = 6
        + (0..6)
            .map(|i| (bits >> (40 + 4 * i) & 7) as i32)
            .sum::<i32>()
            * 8
            / 7;
    (
        (alternate(0) + alternate(16)) << 3 | 4,
        depth,
        unit(bits >> 32) < called,
    )
}

impl Entries {
    /// `rows_in_a_batch` is of the rows of a batch, each of which has the entries of a block.
    fn generate(samples: usize, width: usize, rows_in_a_batch: usize) -> Entries {
        let rows = CELLS / samples;
        let blocks = samples.div_ceil(width);
        let parts: Vec<(usize, usize)> = (0..blocks)
            .flat_map(|block| {
                (0..rows)
                    .step_by(rows_in_a_batch)
                    .map(move |row| (block, row))
            })
            .collect();
        let make = |&(block, first): &(usize, usize)| {
            let cols = block * width..samples.min((block + 1) * width);
            let these = first..rows.min(first + rows_in_a_batch);
            let count = these.len() * cols.len();
            let (mut calls, mut depths) = (Vec::with_capacity(count), Vec::with_capacity(count));
            let mut defined = Vec::with_capacity(count);
            for row in these.clone() {
                for col in cols.clone() {
                    let (call, depth, is_called) = cell(row, col);
                    calls.push(call);
                    depths.push(depth);
                    defined.push(is_called);
                }
            }
            let offsets = OffsetBuffer::<i32>::from_lengths(these.clone().map(|_| cols.len()));
            let nulls = NullBuffer::from(defined);
            let list = |values: Vec<i32>| -> ArrayRef {
                let values = Int32Array::new(values.into(), Some(nulls.clone()));
                let element = Field::new_list_field(values.data_type().clone(), true);
                Arc::new(ListArray::new(
                    element.into(),
                    offsets.clone(),
                    Arc::new(values),
                    None,
                ))
            };
            let columns: Vec<(&str, ArrayRef)> = vec![
                (
                    "block",
                    Arc::new(Int64Array::from(vec![block as i64; these.len()])),
                ),
                (
                    "row",
                    Arc::new(Int64Array::from_iter_values(these.map(|row| row as i64))),
                ),
                ("GT", list(calls)),
                ("DP", list(depths)),
            ];
            let fields = columns
                .iter()
                .map(|(name, column)| Field::new(*name, column.data_type().clone(), false));
            let schema = Schema::new(fields.collect::<Vec<_>>());
            let columns = columns.into_iter().map(|(_, column)| column).collect();
            RecordBatch::try_new(Arc::new(schema), columns).unwrap()
        };
        let threads = std::thread::available_parallelism().unwrap().get();
        let share = parts.len().div_ceil(threads);
        let batches = std::thread::scope(|scope| {
            let threads: Vec<_> = parts
                .chunks(share)
                .map(|parts| scope.spawn(move || parts.iter().map(make).collect::<Vec<_>>()))
                .collect();
            threads
                .into_iter()
                .flat_map(|t| t.join().unwrap())
                .collect()
        });
        Entries {
            samples,
            rows,
            width,
            batches,
        }
    }

    /// The same rows in smaller batches, which share the memory of these.
    fn in_batches_of(&self, rows: usize) -> Vec<RecordBatch> {
        let of = |batch: &RecordBatch| {
            let starts = (0..batch.num_rows()).step_by(rows);
            let slices = starts.map(|at| batch.slice(at, rows.min(batch.num_rows() - at)));
            slices.collect::<Vec<_>>()
        };
        self.batches.iter().flat_map(of).collect()
    }
}

/// Time something, after a first run, and print it with what it gives, which has to be the same in every order.
fn time(name: &str, threads: usize, cells: usize, run: impl Fn() -> f64) {
    let mut check = run();
    let mut times: Vec<f64> = (0..REPEATS)
        .map(|_| {
            let start = Instant::now();
            check = run();
            start.elapsed().as_secs_f64()
        })
        .collect();
    times.sort_by(f64::total_cmp);
    let median = times[REPEATS / 2];
    // Of one thread, for one cell.
    let each = median * 1e9 / cells as f64;
    println!(
        "{name:32} {threads:>2} median {median:.3} min {:.3} max {:.3}  {each:.3} ns a cell  check {check:.6}",
        times[0],
        times[REPEATS - 1],
    );
}

/// Rows of the widest batch that `ENTRIES_IN_A_BATCH` allows.
fn rows_in_a_batch(width: usize) -> usize {
    (hail_exec::df_ext::ENTRIES_IN_A_BATCH / width).max(1)
}

fn orders(samples: usize, threads: usize, only: &str) {
    let full = Entries::generate(samples, samples, rows_in_a_batch(samples).max(16));
    let blocked = Entries::generate(samples, BLOCK, rows_in_a_batch(BLOCK));
    let cells = full.rows * samples;
    println!("{samples} samples, {} rows, {threads} threads", full.rows);
    for with_rows in [false, true] {
        let what = if with_rows { "canary" } else { "columns" };
        let run = |name: &str, run: &dyn Fn() -> f64| {
            if !name.contains(only) {
                return;
            }
            time(&format!("{what}, {name}"), threads, cells, run);
        };
        run("loop, full", &|| loops::full(&full, threads, with_rows, 1));
        run("loop, full in tiles", &|| {
            loops::full(&full, threads, with_rows, 16)
        });
        run("loop, blocked", &|| {
            loops::blocked(&blocked, threads, with_rows)
        });
        let bench = plans::Bench::new(&full, threads, rows_in_a_batch(samples));
        run("plan, full", &|| bench.run(with_rows));
        if samples > BLOCK * 8 {
            let bench = plans::Bench::new(&full, threads, 16);
            run("plan, full, batches of 16", &|| bench.run(with_rows));
        }
        let bench = plans::Bench::new(&blocked, threads, rows_in_a_batch(BLOCK));
        run("plan, blocked", &|| bench.run(with_rows));
        if std::env::var("EXPLAIN").is_ok() {
            println!("{}", bench.explain(with_rows));
        }
    }
}

fn boxes(samples: usize) {
    let full = Entries::generate(samples, samples, rows_in_a_batch(samples));
    println!(
        "{samples} samples, {} rows, cut into parts, 1 thread",
        full.rows
    );
    for parts in [1, 4, 16, 64] {
        let bench = plans::Bench::cut(&full, parts);
        if std::env::var("EXPLAIN").is_ok() {
            println!("{}", bench.explain(false));
        }
        time(
            &format!("columns, {parts} parts"),
            1,
            full.rows * samples,
            || bench.run(false),
        );
    }
}

fn decode(samples: usize) {
    for (name, width) in [("full", samples), ("blocked", BLOCK)] {
        let entries = Entries::generate(samples, width, rows_in_a_batch(width).max(16));
        let properties = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::default()))
            .build();
        let path = std::env::temp_dir().join(format!("loop_order_{}", std::process::id()));
        let file = File::create(&path).unwrap();
        let schema = entries.batches[0].schema();
        let mut writer = ArrowWriter::try_new(file, schema, Some(properties)).unwrap();
        for batch in &entries.batches {
            writer.write(batch).unwrap();
        }
        writer.close().unwrap();
        let file = File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let size = file.metadata().unwrap().len();
        println!("{samples} samples, {name}: {} MB", size / 1_000_000);
        time(&format!("read, {name}"), 1, entries.rows * samples, || {
            let reader =
                ParquetRecordBatchReaderBuilder::try_new(file.try_clone().unwrap()).unwrap();
            let reader = reader
                .with_batch_size(rows_in_a_batch(width))
                .build()
                .unwrap();
            reader.map(|batch| batch.unwrap().num_rows() as f64).sum()
        });
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let number = |i: usize| args[i].parse::<usize>().unwrap();
    match args[1].as_str() {
        "orders" => orders(number(2), number(3), args.get(4).map_or("", String::as_str)),
        "boxes" => boxes(number(2)),
        "decode" => decode(number(2)),
        other => panic!("{other} is not orders, boxes or decode"),
    }
}
