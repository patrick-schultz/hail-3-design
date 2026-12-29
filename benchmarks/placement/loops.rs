//! The same work as loops over the files that have a row for each call and for each block.

use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use arrow::array::{Array, ArrowPrimitiveType, AsArray, RecordBatch};
use arrow::datatypes::{Int32Type, Int64Type};
use datafusion::parquet::arrow::ProjectionMask;
use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

use super::{ROWS, files};

type Loop = fn(&Path, usize) -> f64;

/// The loop for dense calls is `benchmarks/dense_calls/sweep.rs`, which reads the same files.
pub const ALL: [(&str, Loop); 2] = [("calls", calls), ("blocks", blocks)];

/// The counts of each sample: singletons, and what has a quality of at least 0, 20 and 60.
type Counts = Vec<[i64; 4]>;

/// Some columns of a file, a batch at a time.
fn read(path: &Path, names: &[&str]) -> impl Iterator<Item = RecordBatch> {
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
    let schema = reader.parquet_schema();
    let columns = schema.root_schema().get_fields().iter().enumerate();
    let columns = columns.filter(|(_, column)| names.contains(&column.name()));
    let mask = ProjectionMask::roots(schema, columns.map(|(i, _)| i));
    let reader = reader.with_projection(mask).with_batch_size(8192);
    reader.build().unwrap().map(Result::unwrap)
}

fn numbers<'a, T: ArrowPrimitiveType>(batch: &'a RecordBatch, name: &str) -> &'a [T::Native] {
    let column = batch.column_by_name(name).unwrap().as_primitive::<T>();
    assert_eq!(column.null_count(), 0);
    column.values()
}

fn each_strip(dir: &Path, name: &str, threads: usize, run: fn(&Path, &mut Counts)) -> f64 {
    let of_col = files(&dir.join("rows/col"));
    let samples = read(&of_col[0], &["s"]);
    let samples = samples.map(|batch| batch.num_rows()).sum();
    let files = files(&dir.join("rows").join(name));
    let next = AtomicUsize::new(0);
    let work = || {
        let mut counts = vec![[0; 4]; samples];
        while let Some(file) = files.get(next.fetch_add(1, Relaxed)) {
            run(file, &mut counts);
        }
        counts
    };
    let done: Vec<Counts> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let mut all = vec![[0; 4]; samples];
    for counts in done {
        for (all, of_one) in all.iter_mut().zip(counts) {
            all.iter_mut().zip(of_one).for_each(|(all, n)| *all += n);
        }
    }
    let of_sample = all.iter().enumerate().map(|(col, n)| check(col as i64, *n));
    of_sample.sum()
}

/// A number that differs if any count of any sample does.
pub fn check(col: i64, counts: [i64; 4]) -> f64 {
    let [single, any, over_20, over_60] = counts.map(|count| count as f64);
    (7.0 * single + any + 3.0 * over_20 + 5.0 * over_60) * (col % 97 + 1) as f64
}

fn calls(dir: &Path, threads: usize) -> f64 {
    each_strip(dir, "calls", threads, |file, counts| {
        // Every call is read before the first one can be looked at again, so they are held.
        let batches: Vec<_> = read(file, &["col", "row", "LGT", "GQ"]).collect();
        // 0/1 and 1/1, which are all there is.
        let alternate = |call: i32| if call == 12 { 1 } else { 2 };
        let mut alleles = [0_i64; ROWS];
        for batch in &batches {
            let rows = numbers::<Int64Type>(batch, "row");
            for (row, call) in rows.iter().zip(numbers::<Int32Type>(batch, "LGT")) {
                alleles[*row as usize % ROWS] += alternate(*call);
            }
        }
        for batch in &batches {
            let [cols, rows] = ["col", "row"].map(|name| numbers::<Int64Type>(batch, name));
            let qualities = numbers::<Int32Type>(batch, "GQ");
            for ((col, row), quality) in cols.iter().zip(rows).zip(qualities) {
                // The one allele is the one of this call.
                let is_single = alleles[*row as usize % ROWS] == 1;
                let count = &mut counts[*col as usize];
                count[0] += i64::from(is_single);
                count[1] += i64::from(*quality >= 0);
                count[2] += i64::from(*quality >= 20);
                count[3] += i64::from(*quality >= 60);
            }
        }
    })
}

fn blocks(dir: &Path, threads: usize) -> f64 {
    each_strip(dir, "reference", threads, |file, counts| {
        for batch in read(file, &["col", "genome lo", "genome hi", "GQ"]) {
            let cols = numbers::<Int64Type>(&batch, "col");
            let names = ["genome lo", "genome hi", "GQ"];
            let [starts, ends, qualities] = names.map(|name| numbers::<Int32Type>(&batch, name));
            let ends = starts.iter().zip(ends);
            for ((col, (start, end)), quality) in cols.iter().zip(ends).zip(qualities) {
                let length = i64::from(end - start);
                let count = &mut counts[*col as usize];
                count[1] += length * i64::from(*quality >= 0);
                count[2] += length * i64::from(*quality >= 20);
                count[3] += length * i64::from(*quality >= 60);
            }
        }
    })
}
