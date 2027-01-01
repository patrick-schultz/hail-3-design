//! `vds_methods sample_qc|interval_coverage plan|loop|metrics THREADS DIR`: a method of Hail 2 on a generated VDS, by
//! the plan of the prototype or by a loop over the same Parquet files. It prints the times, and writes the result.
//!
//! The loop reads the calls of a strip twice, once to count its alleles and once to count for the samples. Only
//! `sample_qc` has one: that of `interval_coverage` is in `benchmarks/coverage`.

#![allow(clippy::unwrap_used, reason = "a benchmark, over data it generated")]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use arrow::array::{Array, ArrayRef, AsArray, Int64Array, RecordBatch};
use arrow::datatypes::{Int32Type, Int64Type};
use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use datafusion::parquet::arrow::{ArrowWriter, ProjectionMask};
use datafusion::physical_plan::{collect, display::DisplayableExecutionPlan};
use datafusion::prelude::{SessionConfig, SessionContext};
use hail_core::frames::{Action, Frame, FrameKind};
use hail_core::testing::sparse::{ALL_OF_INTERVAL_COVERAGE, ALL_OF_SAMPLE_QC};
use hail_core::types::HailType;
use hail_exec::engine::Engine;
use hail_exec::storage::{Format, NewDataset, StoredFrame};

const REPEATS: usize = 5;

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

fn files(directory: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(directory).unwrap();
    let mut files: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    files.sort();
    files
}

fn column<'a>(batch: &'a RecordBatch, name: &str) -> &'a ArrayRef {
    batch.column_by_name(name).unwrap()
}

async fn action(engine: &Engine, directory: &Path, method: &str) -> Action {
    let vds = engine.open(&directory.join("vds").to_string_lossy()).await;
    let vds = vds.unwrap();
    let table = directory.join("exons").to_string_lossy().into_owned();
    if !Path::new(&table).exists() {
        write_exons(
            engine,
            &table,
            read(&directory.join("exons.parquet"), &["start", "end"]),
        )
        .await;
    }
    let exons = engine.open(&table).await.unwrap();
    let (program, dims) = match method {
        "sample_qc" => (ALL_OF_SAMPLE_QC, "  row : key(locus, alleles)\n"),
        _ => (ALL_OF_INTERVAL_COVERAGE, "  exon : key(start, end)\n"),
    };
    let mut text = program.to_owned();
    let mut frames = Vec::new();
    let stored = [
        ("{R}", "rows"),
        ("{C}", "cols"),
        ("{V}", "calls"),
        ("{B}", "reference"),
    ];
    let stored = stored.map(|(name, frame)| (name, vds.frame(frame).unwrap()));
    for (name, frame) in stored
        .into_iter()
        .chain([("{X}", exons.frame("rows").unwrap())])
    {
        text = text.replace(name, &printed(&frame));
        frames.push(frame);
    }
    let last = files(&directory.join("vds/row")).pop().unwrap();
    let loci = read(&last, &["locus"]);
    // `generate.py` has 25 loci from one row to the next.
    let length = column(&loci, "locus")
        .as_primitive::<Int32Type>()
        .values()
        .last()
        .unwrap()
        + 24;
    let genome = format!("  genome : continuous(chr1, 1..{length})\n");
    let text = format!("dims:\n{dims}  col : unkeyed\n{genome}\n{text}");
    Action::parse(&text, &frames).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

fn printed(frame: &Frame) -> String {
    let FrameKind::Read { source, name, .. } = frame.kind() else {
        panic!("it is stored")
    };
    format!("`{}`@`{}`.{name}", source.path, source.version)
}

async fn write_exons(engine: &Engine, path: &str, rows: RecordBatch) {
    let key = ["start", "end"];
    let frame = StoredFrame {
        top: "exon".into(),
        nested: None,
        fields: key.map(|name| (name.into(), HailType::Int32)).to_vec(),
    };
    let table = NewDataset {
        format: Format::Parquet,
        frames: BTreeMap::from([("rows".into(), frame)]),
        keys: BTreeMap::from([("exon".into(), key.map(Into::into).to_vec())]),
        col_key: vec![],
        files: BTreeMap::from([("exon".into(), vec![rows])]),
        strips: None,
    };
    engine.write(path, &table).await.unwrap();
}

/// What the loop counts for each sample, in this order.
const COUNTS: [&str; 20] = [
    "gq_0",
    "gq_20",
    "gq_60",
    "dp_0",
    "dp_1",
    "dp_10",
    "dp_20",
    "dp_30",
    "n_het",
    "n_hom_var",
    "n_singleton",
    "n_singleton_ti",
    "n_singleton_tv",
    "n_transition",
    "n_transversion",
    "n_insertion",
    "n_deletion",
    "n_star",
    "n_non_ref",
    "n_snp",
];
type Counts = [i64; COUNTS.len()];

/// The place of the count of each kind of allele that `generate.py` writes.
fn kind_of(reference: &str, allele: &str) -> usize {
    match (reference, allele) {
        ("A", "G") => 13,
        ("A", "C" | "T") => 14,
        ("A", "AT") => 15,
        (_, "*") => 17,
        other => panic!("{other:?} is not generated"),
    }
}

fn add(count: &mut Counts, quality: i32, depth: i32, by: i64) {
    for (place, least) in [0, 20, 60].into_iter().enumerate() {
        count[place] += by * i64::from(quality >= least);
    }
    for (place, least) in [0, 1, 10, 20, 30].into_iter().enumerate() {
        count[3 + place] += by * i64::from(depth >= least);
    }
}

fn of_calls(rows: &Path, calls: &Path, counts: &mut [Counts]) {
    // The kinds of the alleles of each row, one list after another.
    let rows = read(rows, &["row", "alleles"]);
    let from = column(&rows, "row").as_primitive::<Int64Type>().value(0);
    let alleles = column(&rows, "alleles").as_list::<i32>();
    let offsets = alleles.value_offsets();
    let values = alleles.values().as_string::<i32>();
    let mut kinds = vec![0; values.len()];
    for ends in offsets.windows(2) {
        let [first, end] = [ends[0], ends[1]].map(|at| usize::try_from(at).unwrap());
        for (at, kind) in kinds.iter_mut().enumerate().take(end).skip(first + 1) {
            *kind = kind_of(values.value(first), values.value(at));
        }
    }

    let calls = read(calls, &["col", "row", "LGT", "LA", "GQ", "DP"]);
    let numbers = |name| column(&calls, name).as_primitive::<Int32Type>().values();
    let coordinates = |name| column(&calls, name).as_primitive::<Int64Type>().values();
    let (local, lists) = (numbers("LGT"), column(&calls, "LA").as_list::<i32>());
    let held = lists.values().as_primitive::<Int32Type>().values();
    let (cols, rows) = (coordinates("col"), coordinates("row"));
    // The places of the two alleles of each call among those of the strip, and whether each is an alternate one.
    let mut ac = vec![0_u32; kinds.len()];
    let pairs = local.iter().zip(rows).zip(lists.value_offsets());
    let pairs = pairs.map(|((call, row), held_from)| {
        let (mut j, mut k) = (call >> 3, 0);
        while j > k {
            k += 1;
            j -= k;
        }
        let first = offsets[usize::try_from(row - from).unwrap()];
        [j, k].map(|local| {
            let allele = held[usize::try_from(held_from + local).unwrap()];
            ac[usize::try_from(first + allele).unwrap()] += 1;
            (usize::try_from(first + allele).unwrap(), allele != 0)
        })
    });
    let pairs: Vec<_> = pairs.collect();
    let (qualities, depths) = (numbers("GQ"), numbers("DP"));
    for (i, pair) in pairs.iter().enumerate() {
        let count = &mut counts[usize::try_from(cols[i]).unwrap()];
        add(count, qualities[i], depths[i], 1);
        let [(a, _), (b, is_other)] = *pair;
        count[8] += i64::from(a != b);
        count[9] += i64::from(a == b && is_other);
        for (at, is_other) in *pair {
            if is_other {
                let (kind, is_single) = (kinds[at], i64::from(ac[at] == 1));
                count[kind] += 1;
                count[10] += is_single;
                count[11] += is_single * i64::from(kind == 13);
                count[12] += is_single * i64::from(kind == 14);
            }
        }
    }
}

fn of_blocks(blocks: &Path, counts: &mut [Counts]) {
    let blocks = read(blocks, &["col", "genome lo", "genome hi", "GQ", "DP"]);
    let numbers = |name| column(&blocks, name).as_primitive::<Int32Type>().values();
    let cols = column(&blocks, "col").as_primitive::<Int64Type>().values();
    let ends = numbers("genome lo").iter().zip(numbers("genome hi"));
    let fields = numbers("GQ").iter().zip(numbers("DP"));
    for ((col, (lo, hi)), (quality, depth)) in cols.iter().zip(ends).zip(fields) {
        let count = &mut counts[usize::try_from(*col).unwrap()];
        add(count, *quality, *depth, i64::from(hi - lo));
    }
}

fn sample_qc(vds: &Path, threads: usize) -> RecordBatch {
    let [rows, calls, blocks] = ["row", "calls", "reference"].map(|name| files(&vds.join(name)));
    let samples = files(&vds.join("col"));
    let samples: usize = samples
        .iter()
        .map(|file| read(file, &["s"]).num_rows())
        .sum();
    let next = AtomicUsize::new(0);
    let work = || {
        let mut counts = vec![[0; COUNTS.len()]; samples];
        loop {
            let task = next.fetch_add(1, Relaxed);
            match (calls.get(task), blocks.get(task.wrapping_sub(calls.len()))) {
                (Some(calls), _) => of_calls(&rows[task], calls, &mut counts),
                (_, Some(blocks)) => of_blocks(blocks, &mut counts),
                _ => return counts,
            }
        }
    };
    let done: Vec<Vec<Counts>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let mut all = vec![[0; COUNTS.len()]; samples];
    for counts in done {
        for (all, of_one) in all.iter_mut().zip(counts) {
            all.iter_mut().zip(of_one).for_each(|(all, n)| *all += n);
        }
    }
    for count in &mut all {
        count[18] = count[8] + count[9];
        count[19] = count[13] + count[14];
    }
    let columns = COUNTS.iter().enumerate().map(|(place, name)| {
        let values = all.iter().map(|count| count[place]);
        (
            *name,
            Arc::new(Int64Array::from_iter_values(values)) as ArrayRef,
        )
    });
    RecordBatch::try_from_iter(columns).unwrap()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (method, way, directory) = (&*args[1], &*args[2], Path::new(&args[4]));
    let threads: usize = args[3].parse().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .build()
        .unwrap();
    let engine = Engine::new(SessionConfig::new().with_target_partitions(threads));
    let action = runtime.block_on(action(&engine, directory, method));
    if way == "metrics" {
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
            let shown = DisplayableExecutionPlan::with_metrics(plan.as_ref());
            println!("{}", shown.indent(false));
        });
        return;
    }
    let run = || match way {
        "loop" => vec![sample_qc(&directory.join("vds"), threads)],
        _ => runtime.block_on(engine.collect(&action)).unwrap().batches,
    };
    let mut result = run();
    let mut times: Vec<f64> = (0..REPEATS)
        .map(|_| {
            let start = Instant::now();
            result = run();
            start.elapsed().as_secs_f64()
        })
        .collect();
    times.sort_by(f64::total_cmp);
    let file = File::create(directory.join(format!("{way}-{method}.parquet"))).unwrap();
    let mut writer = ArrowWriter::try_new(file, result[0].schema(), None).unwrap();
    result.iter().for_each(|batch| writer.write(batch).unwrap());
    writer.close().unwrap();
    println!(
        "{method:17} {way:6} {threads:2} threads: median {:.3} min {:.3} max {:.3}",
        times[REPEATS / 2],
        times[0],
        times[REPEATS - 1],
    );
}
