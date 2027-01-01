//! What a random number costs when it is a function of a seed and a uid.
//!
//! There are two functions, both PMAC over a block cipher: ours, with AES-128, and Hail 2's, with Threefry. See
//! `README.md` for the commands.
#![allow(clippy::unwrap_used, reason = "a benchmark, over data it generated")]

mod pmac;
mod threefry;

use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use datafusion::arrow::array::{AsArray, Int64Array, RecordBatch};
use datafusion::arrow::datatypes::{DataType, Field, Int64Type, Schema};
use datafusion::common::ScalarValue;
use datafusion::datasource::listing::PartitionedFile;
use datafusion::datasource::physical_plan::{FileGroup, FileScanConfigBuilder, ParquetSource};
use datafusion::datasource::source::DataSourceExec;
use datafusion::datasource::table_schema::TableSchemaBuilder;
use datafusion::execution::object_store::ObjectStoreUrl;
use datafusion::logical_expr::Operator;
use datafusion::parquet::arrow::{ArrowWriter, RowNumber};
use datafusion::parquet::file::properties::WriterProperties;
use datafusion::physical_expr::expressions::{binary, col, lit};
use datafusion::physical_plan::{ExecutionPlan, collect};
use datafusion::prelude::SessionContext;

/// The usual uniform number, a multiple of 2⁻⁵³.
#[inline(always)]
fn plain(x: u64) -> f64 {
    (x >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
}

const ROWS: usize = 4096;
const COLS: usize = 4000;

/// The best of five runs, in nanoseconds for each value.
fn time(name: &str, mut row: impl FnMut(i64, &mut [f64])) {
    let mut out = vec![0.0; COLS];
    let best = (0..5).map(|_| {
        let start = Instant::now();
        let mut sum = 0.0;
        for r in 0..ROWS {
            row(black_box(r as i64), &mut out);
            sum += out[r % COLS];
        }
        black_box(sum);
        start.elapsed().as_secs_f64() * 1e9 / (ROWS * COLS) as f64
    });
    println!("{name:<58} {:>6.2}", best.fold(f64::INFINITY, f64::min));
}

/// Whether each way to compute a number gives the same one, and different uids different ones.
fn check_aes() {
    let call = pmac::Call::new(0, 7);
    let mut many = vec![0.0; 1003];
    call.each_entry::<8>(3, &mut many);
    let one = |c| pmac::uniform(call.bits(&[3, c], 0));
    assert_eq!(many, (0..1003).map(one).collect::<Vec<_>>());
    let uids: Vec<i64> = (0..1003).map(|i| i * 31 % 1009).collect();
    call.each_row::<8>(&uids, &mut many);
    let one = |uid: &i64| pmac::uniform(call.bits(&[*uid], 0));
    assert_eq!(many, uids.iter().map(one).collect::<Vec<_>>());

    // Every uid of up to five integers from 0 to 3, with two counters, and with another seed.
    let mut seen = std::collections::HashSet::new();
    let mut count = 0;
    for call in [call, pmac::Call::new(0, 8), pmac::Call::new(1, 7)] {
        for length in 0..=5 {
            for i in 0..4i64.pow(length) {
                let uid: Vec<i64> = (0..length).map(|j| i / 4i64.pow(j) % 4).collect();
                for counter in 0..2 {
                    seen.insert(call.bits(&uid, counter));
                    count += 1;
                }
            }
        }
    }
    println!(
        "{} different results for {count} uids, counters and seeds",
        seen.len()
    );
    assert_eq!(seen.len(), count);
}

fn check_threefry() {
    // `hl.rand_unif(0.0, 1.0, seed=7)` after `hl.init(global_seed=0)`, in Hail 0.2.139. A seed `s` is call `-s - 1`.
    let call = threefry::call(0, -8);
    let cases: [(&str, &[i64], f64); 8] = [
        ("no dataset", &[], 0.2475970635799237),
        ("entry 0, 0", &[0, 0], 0.12367025936305467),
        ("entry 0, 1", &[0, 1], 0.4180813023558084),
        ("entry 0, 2", &[0, 2], 0.19338716700251024),
        ("entry 1, 0", &[1, 0], 0.5493870476627253),
        ("entry 1, 1", &[1, 1], 0.8749988381522422),
        ("entry 1, 2", &[1, 2], 0.0004860762265905069),
        ("a uid of 6", &LONG.0, LONG.1),
    ];
    for (name, uid, expected) in cases {
        let got = threefry::uniform(threefry::bits(call, uid));
        println!(
            "{name:<12} {got:<22} {}",
            if got == expected {
                "as Hail 2"
            } else {
                "DIFFERS"
            }
        );
        assert_eq!(got, expected);
    }
    // The forms that do many at once give the same numbers.
    let (mut one, mut many) = (vec![0.0; 1003], vec![0.0; 1003]);
    threefry::each_entry::<1>(call, [3, 5], &mut one, threefry::uniform);
    threefry::each_entry::<8>(call, [3, 5], &mut many, threefry::uniform);
    assert_eq!(one, many);
    assert_eq!(
        one[17],
        threefry::uniform(threefry::bits(call, &[3, 5, 17]))
    );
}

/// Six integers, so two blocks: row 1 of a table, its elements 2, 0, 1 and 1 after four calls of `explode`, and element 2
/// of an array.
const LONG: ([i64; 6], f64) = ([1, 2, 0, 1, 1, 2], 0.7969137109072671);

fn bench() {
    let call = pmac::Call::new(0, 7);
    println!("ns for each value, {ROWS} rows of {COLS}, one thread");
    time("a product, for comparison", |r, out| {
        let r = r as f64;
        out.iter_mut()
            .enumerate()
            .for_each(|(c, v)| *v = r * c as f64);
    });
    let mut state = [1u64, 2, 3, 4];
    time("xoshiro256++, a generator with a state", |_, out| {
        for v in out {
            let x = state[0]
                .wrapping_add(state[3])
                .rotate_left(23)
                .wrapping_add(state[0]);
            let t = state[1] << 17;
            state[2] ^= state[0];
            state[3] ^= state[1];
            state[1] ^= state[2];
            state[0] ^= state[3];
            state[2] ^= t;
            state[3] = state[3].rotate_left(45);
            *v = plain(x);
        }
    });
    time("AES, for each entry, one at a time", |r, out| {
        call.each_entry::<1>(r, out)
    });
    time("AES, for each entry, 8 at once", |r, out| {
        call.each_entry::<8>(r, out)
    });
    let mut uids: Vec<i64> = (0..COLS as i64).collect();
    time("AES, for each row of a table, 8 at once", |r, out| {
        uids[0] = r;
        call.each_row::<8>(&uids, out);
    });
    let call = threefry::call(0, -8);
    time(
        "Threefry as in Hail 2, for each entry, one at a time",
        |r, out| threefry::each_entry::<1>(call, [0, r], out, threefry::uniform),
    );
    time(
        "Threefry as in Hail 2, for each entry, 4 at once",
        |r, out| threefry::each_entry::<4>(call, [0, r], out, threefry::uniform),
    );
}

/// Whether neighbours are correlated, for 200 seeds with 40 million numbers each. The square of each score is 1 on
/// average if they are not.
fn neighbours() {
    let scores = |seed: i64| {
        let call = pmac::Call::new(0, seed);
        let (mut row, mut above) = (vec![0.0; COLS], vec![0.0; COLS]);
        let (mut left, mut up, mut mean) = (0.0, 0.0, 0.0);
        call.each_entry::<8>(-1, &mut above);
        above.iter_mut().for_each(|v| *v -= 0.5);
        for r in 0..10_000 {
            call.each_entry::<8>(r, &mut row);
            row.iter_mut().for_each(|v| *v -= 0.5);
            mean += row.iter().sum::<f64>();
            left += row.windows(2).map(|two| two[0] * two[1]).sum::<f64>();
            up += row.iter().zip(&above).map(|(a, b)| a * b).sum::<f64>();
            std::mem::swap(&mut row, &mut above);
        }
        let n = (10_000 * COLS) as f64;
        [mean * 12f64.sqrt(), left * 12.0, up * 12.0].map(|sum| sum / n.sqrt())
    };
    let threads = std::thread::available_parallelism().unwrap().get() as i64;
    let all: Vec<[f64; 3]> = std::thread::scope(|scope| {
        let seeds = |t| (t..200).step_by(threads as usize);
        let run = |t| scope.spawn(move || seeds(t).map(scores).collect::<Vec<_>>());
        let runs: Vec<_> = (0..threads).map(run).collect();
        runs.into_iter()
            .flat_map(|run| run.join().unwrap())
            .collect()
    });
    for (i, name) in ["the mean", "neighbours in a row", "neighbours in a column"]
        .iter()
        .enumerate()
    {
        let square = all.iter().map(|z| z[i] * z[i]).sum::<f64>() / all.len() as f64;
        println!(
            "{name:<24} mean square {square:.2}, where chance gives 1 ± 0.1 (one standard deviation)"
        );
        assert!((square - 1.0).abs() < 0.4);
    }
}

/// Three files of 10,000 rows, in row groups of 1,000. A row holds its file and its number, and the scan is asked for
/// both again.
async fn rows() {
    let dir = std::env::temp_dir().join(format!("random_numbers-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let int = |name: &str| Field::new(name, DataType::Int64, false);
    let schema = Arc::new(Schema::new(vec![
        int("stored_file"),
        int("stored_row"),
        int("v"),
    ]));
    let mut files = vec![];
    for f in 0..3i64 {
        let path = dir.join(format!("{f}.parquet"));
        let properties = WriterProperties::builder()
            .set_max_row_group_row_count(Some(1000))
            .build();
        let out = std::fs::File::create(&path).unwrap();
        let mut writer = ArrowWriter::try_new(out, Arc::clone(&schema), Some(properties)).unwrap();
        let column = |g: &dyn Fn(i64) -> i64| {
            Arc::new(Int64Array::from_iter_values((0..10_000).map(g))) as _
        };
        let columns = vec![
            column(&|_| f),
            column(&|r| r),
            column(&|r| r * 7 % 1000 + r / 1000 * 1000),
        ];
        writer
            .write(&RecordBatch::try_new(Arc::clone(&schema), columns).unwrap())
            .unwrap();
        writer.close().unwrap();
        files.push((
            path.display().to_string(),
            std::fs::metadata(&path).unwrap().len(),
        ));
    }
    let number = int("row").with_extension_type(RowNumber);
    let table = TableSchemaBuilder::new(schema)
        .with_table_partition_cols(vec![Arc::new(int("file"))])
        .with_virtual_columns(vec![Arc::new(number)])
        .build();
    for (is_filtered, splits) in [(false, 1), (false, 7), (true, 1), (true, 7)] {
        let all = table.table_schema();
        // It keeps some rows of row groups 4 and 5 of each file.
        let at_least = binary(col("v", all).unwrap(), Operator::GtEq, lit(4900i64), all).unwrap();
        let less = binary(col("v", all).unwrap(), Operator::Lt, lit(5100i64), all).unwrap();
        let mut source = ParquetSource::new(table.clone());
        if is_filtered {
            let both = binary(at_least, Operator::And, less, all).unwrap();
            source = source.with_predicate(both).with_pushdown_filters(true);
        }
        let mut scan =
            FileScanConfigBuilder::new(ObjectStoreUrl::local_filesystem(), Arc::new(source));
        for (f, (path, size)) in files.iter().enumerate() {
            for i in 0..splits {
                let [from, to] = [i, i + 1].map(|i| (size * i / splits) as i64);
                let mut file = PartitionedFile::new(path.clone(), *size).with_range(from, to);
                file.partition_values = vec![ScalarValue::from(f as i64)];
                scan = scan.with_file_group(FileGroup::new(vec![file]));
            }
        }
        let plan = DataSourceExec::from_data_source(scan.build());
        let partitions = plan.properties().output_partitioning().partition_count();
        let batches = collect(plan, SessionContext::new().task_ctx())
            .await
            .unwrap();
        let (mut count, mut same) = (0, 0);
        for batch in &batches {
            let int = |name: &str| {
                batch
                    .column_by_name(name)
                    .unwrap()
                    .as_primitive::<Int64Type>()
            };
            count += batch.num_rows();
            same += (0..batch.num_rows())
                .filter(|&i| {
                    int("file").value(i) == int("stored_file").value(i)
                        && int("row").value(i) == int("stored_row").value(i)
                })
                .count();
        }
        let filter = if is_filtered { "a filter" } else { "no filter" };
        println!(
            "{filter:<10} {partitions:>2} partitions: {same} of {count} rows have the right file and row"
        );
        assert_eq!(
            (same, count),
            (count, if is_filtered { 600 } else { 30_000 })
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::main]
async fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("check") => {
            check_aes();
            check_threefry();
        }
        Some("bench") => bench(),
        Some("neighbours") => neighbours(),
        Some("rows") => rows().await,
        _ => {
            eprintln!("random_numbers check|neighbours|rows|bench");
            std::process::exit(2);
        }
    }
}
