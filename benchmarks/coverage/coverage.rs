//! `coverage VDS EXONS THREADS plan|loop|metrics OUTPUTS`: what the reference blocks of each sample add up to in each
//! exon, by the plan of the prototype or by loops over the same Parquet files.
//!
//! The exons are generated: 150 loci each, evenly spread over the contig. The first output is the sum of the depths,
//! and each other counts the loci with at least some depth.
//!
//! The loops hold a tile for each strip, of the exons that it meets by the samples, and add each overlap to it.

#![allow(clippy::unwrap_used, reason = "a benchmark, over data it generated")]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use arrow::array::{AsArray, Int32Array, RecordBatch};
use arrow::datatypes::{Int32Type, Int64Type};
use datafusion::parquet::arrow::ProjectionMask;
use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use datafusion::physical_plan::{collect, display::DisplayableExecutionPlan};
use datafusion::prelude::{SessionConfig, SessionContext};
use hail_core::frames::{Action, Frame, FrameKind};
use hail_core::types::HailType;
use hail_exec::engine::Engine;
use hail_exec::storage::{Format, NewDataset, StoredFrame};

const REPEATS: usize = 5;
const EXON: i32 = 150;

/// The least depth that each output but the first counts.
const DEPTHS: [i32; 8] = [0, 1, 10, 20, 30, 40, 50, 55];

fn exons(count: i32, length: i32) -> Vec<(i32, i32)> {
    let spacing = length / count;
    let starts = (0..count).map(|i| i * spacing + spacing / 3 + 1);
    starts.map(|start| (start, start + EXON)).collect()
}

fn name(frame: &Frame) -> String {
    let FrameKind::Read { source, name, .. } = frame.kind() else {
        panic!("it is stored")
    };
    format!("`{}`@`{}`.{name}", source.path, source.version)
}

async fn write_exons(engine: &Engine, path: &str, exons: &[(i32, i32)]) {
    let of = |end: fn(&(i32, i32)) -> i32| {
        Arc::new(Int32Array::from_iter_values(exons.iter().map(end))) as arrow::array::ArrayRef
    };
    let rows = [("start", of(|exon| exon.0)), ("end", of(|exon| exon.1))];
    let rows =
        RecordBatch::try_from_iter_with_nullable(rows.map(|(name, column)| (name, column, true)));
    let frame = StoredFrame {
        top: "exon".into(),
        nested: None,
        fields: ["start", "end"]
            .map(|name| (name.into(), HailType::Int32))
            .to_vec(),
    };
    let table = NewDataset {
        format: Format::Parquet,
        frames: BTreeMap::from([("rows".into(), frame)]),
        keys: BTreeMap::from([("exon".into(), vec!["start".into(), "end".into()])]),
        col_key: vec![],
        files: BTreeMap::from([("exon".into(), vec![rows.unwrap()])]),
        strips: None,
    };
    engine.write(path, &table).await.unwrap();
}

async fn action(engine: &Engine, vds: &str, table: &str, length: i32, outputs: usize) -> Action {
    let vds = engine.open(vds).await.unwrap();
    let blocks = vds.frame("reference").unwrap();
    let exons = engine.open(table).await.unwrap().frame("rows").unwrap();
    let mut lines = "  sum_dp[G.x_of[p], c] <- sum(B.DP[p, c])  weight bp(p)\n".to_owned();
    for (i, depth) in DEPTHS.iter().enumerate().take(outputs - 1) {
        writeln!(
            lines,
            "  deep{i}[G.x_of[p], c] <- count()  where B.DP[p, c] >= {depth}  weight bp(p)"
        )
        .unwrap();
    }
    let text = format!(
        "\
dims:
  col : unkeyed
  genome : continuous(chr1, 1..{length})
  exon : key(start, end)

Genome [genome] {{locus}} = points(genome)
X [exon] = read {} {{start, end}}
G [genome] {{+ x_of: ->? exon (ord)}} = lookup(Genome.{{locus}} in X, contains)
B [genome, col] = read {} {{DP}}
F [exon, col] = {{
{lines}}}
collect F
",
        name(&exons),
        name(&blocks),
    );
    Action::parse(&text, &[blocks, exons]).unwrap_or_else(|error| panic!("{error}\n{text}"))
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
    reader.build().unwrap().next().unwrap().unwrap()
}

/// The first exon that the strip meets, and what each output is for each exon from it on and each sample. Also how
/// many overlaps there are.
fn run_strip(
    path: &Path,
    exons: &[(i32, i32)],
    samples: usize,
    outputs: usize,
) -> (usize, Vec<Vec<i64>>, usize) {
    let blocks = read(path, &["col", "genome lo", "genome hi", "DP"]);
    let column = |name: &str| blocks.column_by_name(name).unwrap();
    let cols = column("col").as_primitive::<Int64Type>().values();
    let numbers = |name: &str| column(name).as_primitive::<Int32Type>().values();
    let (los, his, depths) = (numbers("genome lo"), numbers("genome hi"), numbers("DP"));
    let (from, to) = (los.iter().min().unwrap(), his.iter().max().unwrap());
    let first = exons.partition_point(|(_, end)| end <= from);
    let exons = &exons[first..exons.partition_point(|(start, _)| start < to)];
    let mut tiles = vec![vec![0_i64; exons.len() * samples]; outputs];
    let (mut at, mut last, mut overlaps) = (0, i64::MIN, 0);
    for ((&col, (&lo, &hi)), &depth) in cols.iter().zip(los.iter().zip(his)).zip(depths) {
        if col != last {
            (at, last) = (0, col);
        }
        while at < exons.len() && exons[at].1 <= lo {
            at += 1;
        }
        for (x, (start, end)) in exons.iter().enumerate().skip(at) {
            if *start >= hi {
                break;
            }
            overlaps += 1;
            let length = i64::from(hi.min(*end) - lo.max(*start));
            let cell = x * samples + usize::try_from(col).unwrap();
            tiles[0][cell] += length * i64::from(depth);
            for (tile, least) in tiles[1..].iter_mut().zip(DEPTHS) {
                tile[cell] += if depth >= least { length } else { 0 };
            }
        }
    }
    (first, tiles, overlaps)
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

/// The sum of every result, and how many overlaps there are.
fn loops(
    strips: &[PathBuf],
    exons: &[(i32, i32)],
    samples: usize,
    threads: usize,
    outputs: usize,
) -> (i64, usize) {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        while let Some(strip) = strips.get(next.fetch_add(1, Relaxed)) {
            done.push(run_strip(strip, exons, samples, outputs));
        }
        done
    };
    let done: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect()
    });
    let mut whole = vec![vec![0_i64; exons.len() * samples]; outputs];
    let mut overlaps = 0;
    for (first, tiles, of_strip) in done {
        overlaps += of_strip;
        for (whole, tile) in whole.iter_mut().zip(tiles) {
            let whole = whole[first * samples..].iter_mut();
            whole.zip(tile).for_each(|(sum, part)| *sum += part);
        }
    }
    (whole.iter().flatten().sum(), overlaps)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = Path::new(&args[1]);
    let threads: usize = args[3].parse().unwrap();
    let outputs: usize = args[5].parse().unwrap();
    let samples = files(&path.join("col"))
        .iter()
        .map(|file| count(file))
        .sum();
    let strips = files(&path.join("reference"));
    // What `generate.py` of `dense_calls` writes.
    let rows: usize = files(&path.join("row"))
        .iter()
        .map(|file| count(file))
        .sum();
    let length = i32::try_from(rows * 100).unwrap();
    let exons = exons(args[2].parse().unwrap(), length);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .build()
        .unwrap();
    let engine = Engine::new(SessionConfig::new().with_target_partitions(threads));
    let table = format!("{}-exons-{}", path.display(), exons.len());
    let action = runtime.block_on(async {
        if !Path::new(&table).exists() {
            write_exons(&engine, &table, &exons).await;
        }
        action(&engine, &path.to_string_lossy(), &table, length, outputs).await
    });
    let run = || match &*args[4] {
        "loop" => loops(&strips, &exons, samples, threads, outputs).0,
        _ => {
            let batches = runtime.block_on(engine.collect(&action)).unwrap().batches;
            let columns = batches.iter().flat_map(|batch| &batch.columns()[1..]);
            let sums = columns.map(|column| {
                let values = column.as_list::<i32>().values();
                values
                    .as_primitive::<Int64Type>()
                    .values()
                    .iter()
                    .sum::<i64>()
            });
            sums.sum()
        }
    };
    if args[4] == "metrics" {
        runtime.block_on(async {
            let lowered = engine.lower(&action).await.unwrap();
            let plan = engine
                .physical_plans(&lowered)
                .await
                .unwrap()
                .pop()
                .unwrap();
            collect(Arc::clone(&plan), SessionContext::new().task_ctx())
                .await
                .unwrap();
            println!(
                "{}",
                DisplayableExecutionPlan::with_metrics(plan.as_ref()).indent(false)
            );
        });
        return;
    }
    let mut check = 0;
    let mut times: Vec<f64> = (0..=REPEATS)
        .map(|_| {
            let start = Instant::now();
            check = run();
            start.elapsed().as_secs_f64()
        })
        .collect();
    times.remove(0);
    times.sort_by(f64::total_cmp);
    let overlaps = loops(&strips, &exons, samples, threads, outputs).1;
    println!(
        "{} {threads:>2} threads, {outputs} outputs: median {:.3} min {:.3} max {:.3} ({overlaps} overlaps, check {check})",
        args[4],
        times[REPEATS / 2],
        times[0],
        times[REPEATS - 1],
    );
}
