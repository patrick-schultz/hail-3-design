//! Two ways to store the calls and the reference blocks of a VDS: a row for each one, or a row for each
//! sample in a strip, with lists.
//!
//! `placement generate DIR SAMPLES STRIPS ROWS_PER_BLOCK CALLED` writes the same data in both forms.
//! `placement bench DIR THREADS` times hand-written plans on both, and loops over the first form.

#![allow(clippy::unwrap_used, reason = "a benchmark, over data it generated")]

mod kernels;
mod loops;
mod plans;

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use arrow::array::{ArrayRef, Int32Array, Int64Array, ListArray, RecordBatch, StringArray};
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::{Field, Schema};
use datafusion::parquet::arrow::ArrowWriter;
use datafusion::parquet::basic::{Compression, ZstdLevel};
use datafusion::parquet::file::properties::WriterProperties;

/// The rows of a strip.
const ROWS: usize = 4096;
/// Loci from one row to the next.
const SPACING: usize = 100;
/// The part of a sample's genome that blocks cover.
const COVERED: f64 = 0.9;
const REPEATS: usize = 5;

/// `splitmix64`.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1_u64 << 53) as f64
    }

    fn below(&mut self, end: i32) -> i32 {
        (self.unit() * f64::from(end)) as i32
    }
}

/// How often a row is called: as often between 0.001% and 0.01% as between 1% and 10%, with this mean.
fn frequencies(random: &mut Random, samples: usize, mean: f64) -> Vec<f64> {
    let least = 0.5 / samples as f64;
    let mean_up_to = |most: f64| (most - least) / (most / least).ln();
    let (mut low, mut high) = (least, 1.0);
    for _ in 0..60 {
        let middle = f64::midpoint(low, high);
        if mean_up_to(middle) < mean {
            low = middle;
        } else {
            high = middle;
        }
    }
    let of = |unit: f64| least * (high / least).powf(unit);
    (0..ROWS).map(|_| of(random.unit())).collect()
}

/// A sparse frame of one strip: its columns after `strip` and `col`, and where each sample starts.
struct Sparse {
    offsets: Vec<i32>,
    fields: Vec<(&'static str, bool, ArrayRef)>,
}

fn write(path: &Path, strip: usize, batch: &RecordBatch, rows_in_a_group: usize) {
    fs::create_dir_all(path).unwrap();
    let properties = WriterProperties::builder()
        .set_max_row_group_row_count(Some(rows_in_a_group))
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .build();
    let file = File::create(path.join(format!("part-{strip:05}.parquet"))).unwrap();
    let mut writer = ArrowWriter::try_new(file, batch.schema(), Some(properties)).unwrap();
    writer.write(batch).unwrap();
    writer.close().unwrap();
}

fn batch(columns: Vec<(&str, bool, ArrayRef)>) -> RecordBatch {
    let fields = columns
        .iter()
        .map(|(name, can_be_na, column)| Field::new(*name, column.data_type().clone(), *can_be_na));
    let schema = Schema::new(fields.collect::<Vec<_>>());
    let columns = columns.into_iter().map(|(_, _, column)| column).collect();
    RecordBatch::try_new(Arc::new(schema), columns).unwrap()
}

impl Sparse {
    fn write(&self, dir: &Path, name: &str, strip: usize) {
        let samples = self.offsets.len() - 1;
        let strips =
            |rows: usize| -> ArrayRef { Arc::new(Int64Array::from(vec![strip as i64; rows])) };
        let of_sample = self.offsets.windows(2).enumerate();
        let cols = of_sample
            .flat_map(|(col, ends)| std::iter::repeat_n(col as i64, (ends[1] - ends[0]) as usize));
        let cols: Int64Array = cols.collect();
        let mut flat = vec![
            ("strip", false, strips(cols.len())),
            ("col", false, Arc::new(cols) as ArrayRef),
        ];
        flat.extend(self.fields.iter().cloned());
        write(&dir.join("rows").join(name), strip, &batch(flat), 1 << 20);

        let cols = Int64Array::from_iter_values(0..samples as i64);
        let mut lists = vec![
            ("strip", false, strips(samples)),
            ("col", false, Arc::new(cols) as ArrayRef),
        ];
        let offsets = OffsetBuffer::new(self.offsets.clone().into());
        for (name, can_be_na, column) in &self.fields {
            let element = Field::new_list_field(column.data_type().clone(), *can_be_na);
            let list = ListArray::new(element.into(), offsets.clone(), Arc::clone(column), None);
            lists.push((name, false, Arc::new(list)));
        }
        write(&dir.join("lists").join(name), strip, &batch(lists), 1 << 20);
    }
}

fn generate(dir: &Path, samples: usize, strips: usize, rows_per_block: usize, called: f64) {
    let ints = |values: Vec<i32>| -> ArrayRef { Arc::new(Int32Array::from(values)) };
    let (mut num_calls, mut num_blocks) = (0, 0);
    for strip in 0..strips {
        let random = &mut Random(strip as u64 + 1);
        let first = strip * ROWS;
        let rows = first as i64..(first + ROWS) as i64;
        let locus = |row: usize| (row * SPACING + 1) as i32;
        let loci = (first..first + ROWS).map(locus);
        let columns: Vec<(&str, bool, ArrayRef)> = vec![
            (
                "strip",
                false,
                Arc::new(Int64Array::from(vec![strip as i64; ROWS])),
            ),
            ("row", false, Arc::new(Int64Array::from_iter_values(rows))),
            ("locus", true, Arc::new(Int32Array::from_iter_values(loci))),
        ];
        // The loops read them from the first form, and the plans from there too.
        write(&dir.join("rows/row"), strip, &batch(columns), 4096);

        let frequency = frequencies(random, samples, called);
        let (mut offsets, mut rows) = (vec![0], vec![]);
        let [mut calls, mut depths, mut qualities] = [vec![], vec![], vec![]];
        for _ in 0..samples {
            for (v, frequency) in frequency.iter().enumerate() {
                if random.unit() < *frequency {
                    rows.push((first + v) as i64);
                    // 0/1 and 1/1 as Hail 2 packs them, and more of the second in a common variant.
                    calls.push(if random.unit() < *frequency { 20 } else { 12 });
                    depths.push(random.below(60));
                    qualities.push(random.below(100));
                }
            }
            offsets.push(rows.len() as i32);
        }
        num_calls += rows.len();
        let calls = Sparse {
            offsets,
            fields: vec![
                ("row", false, Arc::new(Int64Array::from(rows))),
                ("LGT", true, ints(calls)),
                ("DP", true, ints(depths)),
                ("GQ", true, ints(qualities)),
            ],
        };
        calls.write(dir, "calls", strip);

        let mean = (rows_per_block * SPACING) as f64;
        let (mut offsets, mut starts, mut ends) = (vec![0], vec![], vec![]);
        let [mut depths, mut qualities] = [vec![], vec![]];
        let end = locus(first + ROWS);
        for _ in 0..samples {
            let mut at = locus(first);
            while at < end {
                let length = 1 + (-mean * (1.0 - random.unit()).ln()) as i32;
                let to = end.min(at.saturating_add(length));
                if random.unit() < COVERED {
                    starts.push(at);
                    ends.push(to);
                    depths.push(random.below(60));
                    // In bands, as GATK writes them.
                    qualities.push(random.below(10) * 10);
                }
                at = to;
            }
            offsets.push(starts.len() as i32);
        }
        num_blocks += starts.len();
        let blocks = Sparse {
            offsets,
            fields: vec![
                ("genome lo", false, ints(starts)),
                ("genome hi", false, ints(ends)),
                ("DP", true, ints(depths)),
                ("GQ", true, ints(qualities)),
            ],
        };
        blocks.write(dir, "reference", strip);
    }
    let names = StringArray::from_iter_values((0..samples).map(|i| format!("S{i:06}")));
    let names: Vec<(&str, bool, ArrayRef)> = vec![("s", false, Arc::new(names))];
    write(&dir.join("rows/col"), 0, &batch(names), 4096);
    println!("{samples} samples, {strips} strips, {num_calls} calls, {num_blocks} blocks");
}

fn files(directory: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(directory).unwrap();
    let mut files: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    files.sort();
    files
}

/// The median and the least time of some runs in seconds, and what the last one gave.
fn time<T>(mut run: impl FnMut() -> T) -> (f64, f64, T) {
    run();
    let mut times = vec![];
    let mut last = None;
    for _ in 0..REPEATS {
        let start = Instant::now();
        last = Some(run());
        times.push(start.elapsed().as_secs_f64());
    }
    times.sort_by(f64::total_cmp);
    (times[REPEATS / 2], times[0], last.unwrap())
}

fn report(work: &str, how: &str, (median, least, check): (f64, f64, f64)) {
    println!("{work:<8} {how:<16} median {median:.3} min {least:.3} check {check:.6}");
}

fn bench(dir: &Path, threads: usize, only: &str) {
    for name in ["calls", "reference"] {
        let size = |form: &str| -> u64 {
            let files = files(&dir.join(form).join(name)).into_iter();
            files.map(|file| fs::metadata(file).unwrap().len()).sum()
        };
        let [rows, lists] = ["rows", "lists"].map(|form| size(form) as f64 / 1e6);
        println!("{name}: {rows:.1} MB as rows, {lists:.1} MB as lists");
    }
    let bench = plans::Bench::new(dir, threads, plans::PARQUET);
    if std::env::var_os("EXPLAIN").is_some() {
        bench.explain(only);
        return;
    }
    for (work, run) in loops::ALL {
        if work.contains(only) {
            report(work, "loop", time(|| run(dir, threads)));
        }
    }
    for (work, how) in bench.names() {
        if format!("{work}, {how}").contains(only) {
            report(work, how, time(|| bench.run(work, how)));
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let number = |i: usize| -> usize { args[i].parse().unwrap() };
    let dir = Path::new(&args[2]);
    match args[1].as_str() {
        "generate" => generate(
            dir,
            number(3),
            number(4),
            number(5),
            args[6].parse().unwrap(),
        ),
        "bench" => bench(dir, number(3), args.get(4).map_or("", String::as_str)),
        other => panic!("{other} is not generate or bench"),
    }
}
