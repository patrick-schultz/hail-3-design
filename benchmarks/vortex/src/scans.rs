//! Scans of the dense matrix table, and one plan that is sent to workers.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use arrow::array::{Array, ArrayRef, AsArray, RecordBatch};
use arrow::datatypes::{DataType, Float64Type, Int32Type, Int64Type};
use datafusion::datasource::listing::{
    ListingOptions, ListingTable, ListingTableConfig, ListingTableUrl,
};
use datafusion::error::Result;
use datafusion::functions_aggregate::expr_fn::{count, sum};
use datafusion::logical_expr::{col, lit};
use datafusion::object_store::path::Path as StorePath;
use datafusion::physical_plan::displayable;
use datafusion::prelude::{DataFrame, SessionConfig, SessionContext};
use futures::StreamExt;
use hail_exec::df_ext::register;
use hail_exec::distributed::{Cluster, Executor, Task, TaskError, TaskOutput, Worker, execute};
use tokio::runtime::Runtime;
use vortex::VortexSessionDefault;
use vortex::io::session::RuntimeSessionExt;
use vortex::session::VortexSession;

use crate::codec::WithVortex;
use crate::files::{self, FORMS, Form};
use crate::store::{Counting, counting};
use crate::{memory, runtime};

const REPEATS: usize = 5;

struct Tables {
    context: SessionContext,
    store: Option<Arc<Counting>>,
    session: VortexSession,
}

impl Tables {
    /// On the disk, or on a store that counts what is read.
    fn new(runtime: &Runtime, threads: usize, counts: bool) -> Tables {
        let _inside = runtime.enter();
        let mut config = SessionConfig::new()
            .with_target_partitions(threads)
            .with_batch_size(64);
        let options = config.options_mut();
        options.optimizer.enable_round_robin_repartition = false;
        options.optimizer.repartition_file_scans = false;
        let context = SessionContext::new_with_config(config);
        register(&context);
        let store = counts.then(counting);
        if let Some(store) = &store {
            let url = ListingTableUrl::parse("file:///").unwrap();
            context.register_object_store(url.object_store().as_ref(), store.clone());
        }
        Tables {
            context,
            store,
            session: VortexSession::default().with_tokio(),
        }
    }

    fn table(&self, dir: &Path, shape: &str, form: Form) -> DataFrame {
        let dir = dir.canonicalize().unwrap().join(shape);
        let keys = if shape == "blocks" {
            &["block", "row"][..]
        } else {
            &["row"]
        };
        let order = keys.iter().map(|key| col(*key).sort(true, false)).collect();
        let options = ListingOptions::new(files::format(form, &self.session))
            .with_file_extension(files::extension(form))
            .with_file_sort_order(vec![order]);
        let files = dir.join(form.name());
        let url = ListingTableUrl::parse(format!("file://{}/", files.display())).unwrap();
        let config = ListingTableConfig::new(url)
            .with_listing_options(options)
            .with_schema(files::schema(&dir.join("parquet")));
        self.context
            .read_table(Arc::new(ListingTable::try_new(config).unwrap()))
            .unwrap()
    }
}

/// The sum of the numbers of a column, or of what its lists hold.
fn total(column: &ArrayRef) -> f64 {
    match column.data_type() {
        DataType::List(_) => {
            let list = column.as_list::<i32>();
            let (start, end) = (list.value_offsets()[0], list.value_offsets()[list.len()]);
            total(&list.values().slice(start as usize, (end - start) as usize))
        }
        DataType::Int32 => arrow::compute::sum(
            &arrow::compute::kernels::cast::cast(column, &DataType::Int64)
                .unwrap()
                .as_primitive::<Int64Type>()
                .clone(),
        )
        .unwrap_or(0) as f64,
        DataType::Int64 => {
            arrow::compute::sum(column.as_primitive::<Int64Type>()).unwrap_or(0) as f64
        }
        DataType::Float64 => column.as_primitive::<Float64Type>().values().iter().sum(),
        other => panic!("a sum of {other}"),
    }
}

/// The elements that are not `NA`, which reads every value once.
fn check(batch: &RecordBatch) -> f64 {
    batch
        .columns()
        .iter()
        .map(|column| match column.data_type() {
            DataType::List(_) => {
                let list = column.as_list::<i32>();
                let (start, end) = (
                    list.value_offsets()[0] as usize,
                    list.value_offsets()[list.len()] as usize,
                );
                let values = list.values().slice(start, end - start);
                if *values.data_type() == DataType::Float64 {
                    return total(&values);
                }
                let values = values.as_primitive::<Int32Type>();
                let sum: i64 = match values.nulls() {
                    None => values.values().iter().map(|v| i64::from(*v)).sum(),
                    Some(nulls) => values
                        .values()
                        .iter()
                        .zip(nulls.iter())
                        .map(|(v, there)| if there { i64::from(*v) } else { 0 })
                        .sum(),
                };
                sum as f64
            }
            _ => total(column),
        })
        .sum()
}

fn cpu() -> f64 {
    // SAFETY: it fills a struct that is ours.
    let usage = unsafe {
        let mut usage = std::mem::zeroed::<libc::rusage>();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let seconds = |time: libc::timeval| time.tv_sec as f64 + f64::from(time.tv_usec) / 1e6;
    seconds(usage.ru_utime) + seconds(usage.ru_stime)
}

type Query = (
    &'static str,
    &'static str,
    fn(DataFrame) -> Result<DataFrame>,
);

const QUERIES: [Query; 12] = [
    ("af only", "whole", |t| t.select_columns(&["af"])),
    ("DP", "whole", |t| t.select_columns(&["DP"])),
    ("GT, DP, GQ", "whole", |t| {
        t.select_columns(&["GT", "DP", "GQ"])
    }),
    // One row in ten, all over the file.
    ("DP, af > 0.21", "whole", |t| {
        t.filter(col("af").gt(lit(0.2134)))?.select_columns(&["DP"])
    }),
    // One row in ten of each file, in one stretch.
    ("DP, tenth", "whole", |t| {
        let file = |i: i64| {
            let row = || col("row");
            row()
                .gt_eq(lit(i * 4096))
                .and(row().lt(lit(i * 4096 + 410)))
        };
        let filter = file(0).or(file(1)).or(file(2)).or(file(3));
        t.filter(filter)?.select_columns(&["DP"])
    }),
    // The same rows, by a function that Vortex does not have.
    ("DP, tenth by %", "whole", |t| {
        let at = col("row") % lit(4096_i64);
        t.filter(at.lt(lit(410_i64)))?.select_columns(&["DP"])
    }),
    // A sixteenth of the first file, in one piece.
    ("DP, 256 rows", "whole", |t| {
        t.filter(
            col("row")
                .gt_eq(lit(1024_i64))
                .and(col("row").lt(lit(1280_i64))),
        )?
        .select_columns(&["DP"])
    }),
    ("none, af > 2", "whole", |t| {
        t.filter(col("af").gt(lit(2.0)))?.select_columns(&["DP"])
    }),
    ("DP", "blocks", |t| t.select_columns(&["DP"])),
    ("GT, DP, GQ", "blocks", |t| {
        t.select_columns(&["GT", "DP", "GQ"])
    }),
    ("tiles", "tiles", |t| t.select_columns(&["tile"])),
    ("DP of one block", "blocks", |t| {
        t.filter(col("block").eq(lit(3_i64)))?
            .select_columns(&["DP"])
    }),
];

pub fn bench(dir: &Path, threads: usize, only: &str) {
    for shape in ["whole", "blocks", "tiles"] {
        for form in FORMS {
            let size = files::size(&dir.join(shape).join(form.name())) as f64 / 1e6;
            println!("size {shape:<7} {:<15} {size:>7.1} MB", form.name());
        }
    }
    let runtime = runtime(threads);
    println!(
        "{:<16} {:<7} {:<15} {:>7} {:>7} {:>8} {:>8} {:>9} check",
        "read", "shape", "form", "s", "cpu s", "peak MB", "read MB", "requests"
    );
    let mut checks = vec![];
    for (name, shape, query) in QUERIES {
        if !format!("{name} {shape}").contains(only) {
            continue;
        }
        checks.clear();
        for form in FORMS {
            let tables = Tables::new(&runtime, threads, false);
            let frame = query(tables.table(dir, shape, form)).unwrap();
            let plan = runtime.block_on(frame.create_physical_plan()).unwrap();
            if std::env::var_os("EXPLAIN").is_some() {
                println!("{name}\n{}", displayable(plan.as_ref()).indent(false));
                continue;
            }
            let (mut times, mut cpus, mut peak, mut sum) = (vec![], vec![], 0, 0.0);
            let mut read = (0, 0);
            for repeat in 0..=REPEATS + 1 {
                let counts = repeat > REPEATS;
                // A plan of its own, so that nothing the last one kept is used again.
                let tables = Tables::new(&runtime, threads, counts);
                let frame = query(tables.table(dir, shape, form)).unwrap();
                let plan = runtime.block_on(frame.create_physical_plan()).unwrap();
                tables.store.as_ref().map(|store| store.take());
                let before = memory::reset();
                let (start, used) = (Instant::now(), cpu());
                sum = runtime.block_on(async {
                    let parts = (0..plan.properties().partitioning.partition_count()).map(|i| {
                        let stream = plan.execute(i, tables.context.task_ctx()).unwrap();
                        tokio::spawn(async move {
                            stream
                                .fold(0.0, async |all, batch| all + check(&batch.unwrap()))
                                .await
                        })
                    });
                    let mut sum = 0.0;
                    for part in parts.collect::<Vec<_>>() {
                        sum += part.await.unwrap();
                    }
                    sum
                });
                if let Some(store) = &tables.store {
                    read = store.take();
                    continue;
                }
                if repeat > 0 {
                    times.push(start.elapsed().as_secs_f64());
                    cpus.push(cpu() - used);
                }
                // It depends on which pieces happen to be ready together.
                peak = peak.max(memory::peak() - before);
            }
            times.sort_by(f64::total_cmp);
            cpus.sort_by(f64::total_cmp);
            println!(
                "{name:<16} {shape:<7} {:<15} {:>7.3} {:>7.3} {:>8.1} {:>8.1} {:>9} {sum}",
                form.name(),
                times[REPEATS / 2],
                cpus[REPEATS / 2],
                peak as f64 / 1e6,
                read.1 as f64 / 1e6,
                read.0,
            );
            checks.push(sum);
        }
        assert!(
            checks
                .iter()
                .all(|sum| (sum - checks[0]).abs() <= 1e-9 * sum.abs()),
            "{checks:?}"
        );
    }
}

/// Whether the rows of a file come in order, which the plan is told, when a filter leaves some of each
/// piece and many pieces are read at a time.
pub fn order(dir: &Path) {
    let runtime = runtime(8);
    for form in FORMS {
        for _ in 0..20 {
            let tables = Tables::new(&runtime, 1, false);
            let frame = tables
                .table(dir, "whole", form)
                .filter(col("af").gt(lit(0.001)))
                .unwrap()
                .select_columns(&["row", "GT"])
                .unwrap()
                .sort(vec![col("row").sort(true, false)])
                .unwrap();
            let plan = runtime
                .block_on(frame.clone().create_physical_plan())
                .unwrap();
            let plan = displayable(plan.as_ref()).indent(false).to_string();
            assert!(!plan.contains("SortExec"), "{plan}");
            let batches = runtime.block_on(frame.collect()).unwrap();
            let rows = batches
                .iter()
                .flat_map(|b| b.column(0).as_primitive::<Int64Type>().values().to_vec());
            let rows: Vec<i64> = rows.collect();
            assert!(rows.len() > 1000 && rows.is_sorted(), "{}", form.name());
        }
        println!("{} is in order, with no sort", form.name());
    }
}

/// Runs a task here, after it was written to bytes and read again.
#[derive(Debug)]
struct Here(Worker);

#[async_trait::async_trait]
impl Executor for Here {
    fn workers(&self) -> usize {
        4
    }

    async fn run(&self, task: &Task) -> Result<TaskOutput, TaskError> {
        Ok(self.0.run(task).await?)
    }
}

/// A filter that the scan takes and a grouping that needs an exchange, run as tasks.
pub fn send(dir: &Path) {
    let runtime = runtime(4);
    for form in FORMS {
        let tables = Tables::new(&runtime, 4, false);
        let codec = || Arc::new(WithVortex(tables.session.clone()));
        let frame = tables
            .table(dir, "whole", form)
            .filter(col("af").gt(lit(0.2134)))
            .unwrap()
            .aggregate(
                vec![(col("row") % lit(7_i64)).alias("of")],
                vec![
                    count(datafusion::prelude::ident("DP")).alias("n"),
                    sum(col("af")).alias("af"),
                    sum(col("locus")).alias("locus"),
                ],
            )
            .unwrap();
        let scratch = std::env::temp_dir().join("vortex_benchmark");
        std::fs::create_dir_all(&scratch).unwrap();
        let cluster = Cluster {
            executor: Arc::new(Here(Worker::new(tables.context.clone(), codec()))),
            codec: codec(),
            store: ListingTableUrl::parse("file:///").unwrap().object_store(),
            scratch: StorePath::from_absolute_path(scratch).unwrap(),
        };
        let plan = runtime.block_on(frame.create_physical_plan()).unwrap();
        println!(
            "{}\n{}",
            form.name(),
            displayable(plan.as_ref()).indent(false)
        );
        let result = runtime
            .block_on(execute(plan, tables.context.task_ctx(), &cluster))
            .unwrap();
        let mut rows: Vec<String> = vec![];
        for batch in result.iter().flatten() {
            let column = |i: usize| batch.column(i);
            for row in 0..batch.num_rows() {
                rows.push(format!(
                    "{} {} {:.9} {}",
                    column(0).as_primitive::<Int64Type>().value(row),
                    column(1).as_primitive::<Int64Type>().value(row),
                    column(2).as_primitive::<Float64Type>().value(row),
                    column(3).as_primitive::<Int64Type>().value(row),
                ));
            }
        }
        rows.sort();
        println!("{}\n", rows.join("\n"));
    }
}
