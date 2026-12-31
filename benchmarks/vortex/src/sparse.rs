//! The plans of `benchmarks/placement` on its calls and reference blocks, as Vortex files.

use std::fs::File;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use arrow::array::RecordBatch;
use arrow::compute::concat_batches;
use datafusion::datasource::table_schema::TableSchema;
use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use tokio::runtime::Runtime;
use vortex::VortexSessionDefault;
use vortex::io::session::RuntimeSessionExt;
use vortex::session::VortexSession;
use vortex_datafusion::VortexSource;

use crate::files::{Form, size, write};
use crate::plans::{self, Bench, Format};
use crate::{files, loops, runtime};

const REPEATS: usize = 5;

/// Vortex starts its work on the runtime of the session, which has as many threads as the plan.
static SESSION: OnceLock<VortexSession> = OnceLock::new();

const VORTEX: Format = Format {
    suffix: ".vortex",
    source: |schema| {
        let table = TableSchema::from(Arc::clone(schema));
        Arc::new(VortexSource::new(table, SESSION.get().unwrap().clone()))
    },
};
const VORTEX_LISTS: Format = Format {
    suffix: ".vortex-lists",
    ..VORTEX
};
const VORTEX_COMPACT: Format = Format {
    suffix: ".vortex-compact",
    ..VORTEX
};

const WRITTEN: [(Form, Format); 3] = [
    (Form::Vortex, VORTEX),
    (Form::VortexLists, VORTEX_LISTS),
    (Form::VortexCompact, VORTEX_COMPACT),
];

fn read(path: &Path) -> RecordBatch {
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
    let schema = Arc::clone(reader.schema());
    let batches: Vec<_> = reader.build().unwrap().map(Result::unwrap).collect();
    concat_batches(&schema, &batches).unwrap()
}

/// Write the Parquet files that `placement generate` left in a directory again, next to them.
pub async fn convert(dir: &Path) {
    let calls = ["calls", "reference"];
    let frames = calls.map(|name| ("lists", name)).into_iter();
    for (placement, name) in frames
        .chain(calls.map(|name| ("rows", name)))
        .chain([("rows", "row")])
    {
        let from = dir.join(placement).join(name);
        for (i, path) in files(&from).iter().enumerate() {
            let batch = read(path);
            for (form, format) in WRITTEN {
                let to = dir.join(placement).join(format!("{name}{}", format.suffix));
                // A list has hundreds of elements, so a piece has fewer of them than of rows.
                let block = if placement == "lists" { 512 } else { 8192 };
                write(&to, i, form, &batch, 1 << 20, block).await;
            }
        }
    }
}

fn report(work: &str, how: &str, format: &str, run: impl Fn() -> f64) -> f64 {
    let mut times = vec![];
    let mut check = run();
    for _ in 0..REPEATS {
        let start = Instant::now();
        check = run();
        times.push(start.elapsed().as_secs_f64());
    }
    times.sort_by(f64::total_cmp);
    let (median, least) = (times[REPEATS / 2], times[0]);
    println!("{work:<9} {how:<14} {format:<15} {median:.4} least {least:.4} check {check:.6}");
    check
}

pub fn bench(dir: &Path, threads: usize) {
    let runtime: Runtime = runtime(threads);
    {
        let _inside = runtime.enter();
        SESSION.set(VortexSession::default().with_tokio()).unwrap();
    }
    let formats = [
        ("parquet", plans::PARQUET),
        ("vortex", VORTEX),
        ("vortex-lists", VORTEX_LISTS),
        ("vortex-compact", VORTEX_COMPACT),
    ];
    for (name, format) in formats {
        for frame in ["calls", "reference"] {
            let of = |placement: &str| {
                size(
                    &dir.join(placement)
                        .join(format!("{frame}{}", format.suffix)),
                ) as f64
                    / 1e6
            };
            println!(
                "size {frame:<10} {name:<15} {:>6.1} MB as rows {:>6.1} MB as lists",
                of("rows"),
                of("lists")
            );
        }
    }
    let benches = formats.map(|(name, format)| (name, Bench::new(dir, threads, format)));
    if std::env::var_os("EXPLAIN").is_some() {
        return benches[1].1.explain("");
    }
    for (work, run) in loops::ALL {
        report(work, "a loop", "parquet", || run(dir, threads));
    }
    for (work, how) in benches[0].1.names() {
        // Rows in the plan too, which `benchmarks/placement` found to be slower.
        if how == "array_agg" || (how == "rows" && !work.starts_with("read")) {
            continue;
        }
        let checks = benches.iter();
        let checks = checks.map(|(name, bench)| report(work, how, name, || bench.run(work, how)));
        let checks: Vec<_> = checks.collect();
        // The threads add their means in any order, which moves the last digit.
        let is_same = |check: &f64| (check / checks[0] - 1.0).abs() < 1e-12;
        assert!(checks.iter().all(is_same), "{checks:?}");
    }
}
