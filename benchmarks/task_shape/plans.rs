//! The two pieces of work as hand-written plans, and running them as tasks.
//!
//! ```text
//! statistics, whole rows   γ[; each(mean)(DP), each(mean)(DP * DP)](E)
//!             blocks       γ[block; the same](E)
//! regression, whole rows   π[row, sums(x, Y)](E)
//!             blocks       γ[row; each(sum)(sums(x, Y[block]))](E)
//! ```

use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use arrow::array::{Array, ArrayRef, AsArray, Float64Array, ListArray, RecordBatch};
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::{DataType, Field, Float64Type, Int32Type, Int64Type};
use async_trait::async_trait;
use datafusion::common::Result;
use datafusion::datasource::provider_as_source;
use datafusion::execution::object_store::ObjectStoreUrl;
use datafusion::execution::{SessionStateBuilder, TaskContext};
use datafusion::logical_expr::{
    ColumnarValue, LogicalPlan, LogicalPlanBuilder, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
    Signature, Volatility, col, ident, lit,
};
use datafusion::object_store::local::LocalFileSystem;
use datafusion::object_store::path::Path;
use datafusion::physical_optimizer::optimizer::PhysicalOptimizer;
use datafusion::physical_plan::displayable;
use datafusion::prelude::{DataFrame, SessionConfig, SessionContext};
use hail_core::aggregators::{each, resolve};
use hail_core::functions::lists::{element, zip_map};
use hail_core::tiles::add_gram;
use hail_core::types::HailType;
use hail_exec::df_ext::{NumberParametersLast, Planner, aggregate_udf, register};
use hail_exec::distributed::{Cluster, Executor, Task, TaskError, TaskOutput, Worker, execute};
use tokio::runtime::Runtime;

use super::entries::{BLOCK, Boxes, Entries, Scan, WithEntries, random};
use super::memory;

/// The least depth of an entry that counts.
const DEPTH: i32 = 10;

/// How many samples are multiplied at once, so that what is multiplied stays in the cache. It is the same for both
/// shapes.
const TILE: usize = 512;

/// How many tasks run at once.
pub fn workers() -> usize {
    std::thread::available_parallelism().unwrap().get()
}

/// Tasks of a stage that ran.
pub struct Stage {
    name: Path,
    pub tasks: usize,
    pub bytes: usize,
    /// The most memory that was allocated since the run began, until its last task ended.
    pub peak: usize,
    start: Instant,
    pub seconds: f64,
}

/// Runs tasks on the threads of this process.
struct Threads {
    worker: Arc<Worker>,
    stages: Mutex<Vec<Stage>>,
}

impl fmt::Debug for Threads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.worker)
    }
}

#[async_trait]
impl Executor for Threads {
    fn workers(&self) -> usize {
        workers()
    }

    async fn run(&self, task: &Task) -> Result<TaskOutput, TaskError> {
        let start = Instant::now();
        let (worker, sent) = (Arc::clone(&self.worker), task.clone());
        let output = tokio::spawn(async move { worker.run(&sent).await });
        let output = output.await.unwrap()?;
        let mut stages = self.stages.lock().unwrap();
        let known = stages.iter().position(|stage| stage.name == task.stage);
        let known = known.unwrap_or_else(|| {
            stages.push(Stage {
                name: task.stage.clone(),
                tasks: 0,
                bytes: 0,
                peak: 0,
                start,
                seconds: 0.0,
            });
            stages.len() - 1
        });
        let stage = &mut stages[known];
        stage.tasks += 1;
        stage.bytes += output.bytes.iter().sum::<u64>() as usize;
        stage.peak = memory::peak();
        stage.start = stage.start.min(start);
        stage.seconds = stage.start.elapsed().as_secs_f64();
        Ok(output)
    }
}

/// What a run took.
pub struct Run {
    pub seconds: f64,
    pub stages: Vec<Stage>,
    /// Seconds after the last stage, which the driver spends alone.
    pub last: f64,
    /// The most memory that was allocated, above what was before the run.
    pub peak: usize,
    pub check: f64,
}

pub struct Bench {
    runtime: Runtime,
    context: SessionContext,
    plan: LogicalPlan,
    threads: Arc<Threads>,
    cluster: Cluster,
}

fn session(batch_size: usize) -> SessionContext {
    let mut config = SessionConfig::new()
        .with_target_partitions(workers())
        .with_batch_size(batch_size);
    config
        .options_mut()
        .optimizer
        .enable_round_robin_repartition = false;
    let mut rules = PhysicalOptimizer::new().rules;
    rules.insert(0, Arc::new(NumberParametersLast));
    let state = SessionStateBuilder::new()
        .with_config(config)
        .with_default_features()
        .with_physical_optimizer_rules(rules)
        .with_query_planner(Arc::new(Planner))
        .build();
    let context = SessionContext::new_with_state(state);
    register(&context);
    context.register_udf(sums());
    let files = Arc::new(LocalFileSystem::new());
    context.register_object_store(files_url().as_ref(), files);
    context
}

fn files_url() -> ObjectStoreUrl {
    ObjectStoreUrl::parse("file:///").unwrap()
}

impl Bench {
    fn new(
        scan: Scan,
        batch_size: usize,
        plan: impl FnOnce(LogicalPlanBuilder) -> Result<LogicalPlanBuilder>,
    ) -> Bench {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers())
            .enable_all()
            .build()
            .unwrap();
        let scan = LogicalPlanBuilder::scan("e", provider_as_source(Arc::new(scan)), None).unwrap();
        let threads = Arc::new(Threads {
            worker: Arc::new(Worker::new(session(batch_size), Arc::new(WithEntries))),
            stages: Mutex::default(),
        });
        let directory = std::env::temp_dir().join("task_shape");
        std::fs::create_dir_all(&directory).unwrap();
        let cluster = Cluster {
            executor: Arc::<Threads>::clone(&threads),
            codec: Arc::new(WithEntries),
            store: files_url(),
            scratch: Path::from_absolute_path(directory).unwrap(),
        };
        Bench {
            runtime,
            context: session(batch_size),
            plan: plan(scan).unwrap().build().unwrap(),
            threads,
            cluster,
        }
    }

    /// The mean of the depth and of its square, for each sample.
    pub fn statistics(
        entries: &Arc<Entries>,
        boxes: Boxes,
        together: usize,
        by_block: bool,
    ) -> Bench {
        let scan = Scan::new(entries, boxes, together);
        Bench::new(scan, together, |entries| {
            let int = || element(0, &DataType::Int32);
            let is_deep =
                datafusion::functions::expr_fn::coalesce(vec![int().gt_eq(lit(DEPTH)), lit(false)]);
            let square = zip_map(vec![col("x")], int() * int()).alias("square");
            let exists = zip_map(vec![col("x")], is_deep).alias("exists");
            let mean = |value: &str| {
                let mean = each(resolve("mean", &[HailType::Int32]).unwrap());
                let mean = aggregate_udf("each(mean)".into(), mean, true);
                mean.call(vec![ident(value), col("exists")]).alias(value)
            };
            let by = if by_block { vec![col("block")] } else { vec![] };
            entries
                .project(vec![col("block"), col("x"), square, exists])?
                .aggregate(by, vec![mean("x"), mean("square")])?
                .project(vec![col("x"), col("square")])
        })
    }

    /// For each row and phenotype, the sum of the phenotype times the alternate alleles, and its sum where the call is
    /// missing.
    pub fn regression(
        entries: &Arc<Entries>,
        boxes: Boxes,
        together: usize,
        by_block: bool,
    ) -> Bench {
        let scan = Scan::new(entries, boxes, together);
        Bench::new(scan, together, |entries| {
            let sums = sums().call(vec![col("block"), col("x")]).alias("sums");
            let entries = entries.project(vec![col("row"), sums])?;
            if !by_block {
                return Ok(entries);
            }
            let sum = each(resolve("sum", &[HailType::Float64]).unwrap());
            let sum = aggregate_udf("each(sum)".into(), sum, false);
            let sum = sum.call(vec![col("sums")]).alias("sums");
            entries.aggregate(vec![col("row")], vec![sum])
        })
    }

    fn physical(&self) -> Arc<dyn datafusion::physical_plan::ExecutionPlan> {
        let frame = DataFrame::new(self.context.state(), self.plan.clone());
        self.runtime.block_on(frame.create_physical_plan()).unwrap()
    }

    pub fn run(&self) -> Run {
        let before = memory::reset();
        let start = Instant::now();
        let context = Arc::new(TaskContext::from(&self.context.state()));
        let run = execute(self.physical(), context, &self.cluster);
        let result = self.runtime.block_on(run).unwrap();
        let seconds = start.elapsed().as_secs_f64();
        let peak = memory::peak() - before;
        let mut stages = std::mem::take(&mut *self.threads.stages.lock().unwrap());
        for stage in &mut stages {
            stage.peak -= before;
        }
        let last = stages.last().unwrap();
        let last = seconds - (last.start - start).as_secs_f64() - last.seconds;
        let batches = result.iter().flatten();
        let check = batches.flat_map(RecordBatch::columns).map(total).sum();
        Run {
            seconds,
            stages,
            last,
            peak,
            check,
        }
    }

    pub fn explain(&self) -> String {
        displayable(self.physical().as_ref())
            .indent(false)
            .to_string()
    }
}

/// The sum of the numbers in a column of lists, or 0 for any other column.
fn total(column: &ArrayRef) -> f64 {
    let Some(lists) = column.as_list_opt::<i32>() else {
        return 0.0;
    };
    let ends = [0, lists.len()].map(|i| lists.value_offsets()[i] as usize);
    let values = lists.values().as_primitive::<Float64Type>();
    values.values()[ends[0]..ends[1]].iter().sum()
}

/// A row for each sample, of a value for each phenotype.
struct Phenotypes {
    count: usize,
    values: Vec<f64>,
}

static PHENOTYPES: OnceLock<Phenotypes> = OnceLock::new();

/// Generate the phenotypes, once.
pub fn phenotypes(samples: usize, count: usize) {
    PHENOTYPES.get_or_init(|| {
        let mut values = vec![0.0; samples * count];
        std::thread::scope(|scope| {
            let share = values.len().div_ceil(workers());
            for (part, values) in values.chunks_mut(share).enumerate() {
                scope.spawn(move || {
                    for (i, value) in values.iter_mut().enumerate() {
                        // Whole numbers, so that their sums do not depend on the order.
                        let bits = random((part * share + i) as u64 | 1 << 60);
                        *value = (bits >> 56) as f64 - 128.0;
                    }
                });
            }
        });
        Phenotypes { count, values }
    });
}

/// `sums(block, x)`: for each row the two sums for every phenotype, first those with the alleles. The rows of a batch
/// are multiplied at once, [`TILE`] samples at a time.
fn sums() -> ScalarUDF {
    ScalarUDF::from(Sums(Signature::any(2, Volatility::Immutable)))
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Sums(Signature);

impl ScalarUDFImpl for Sums {
    fn name(&self) -> &'static str {
        "sums"
    }

    fn signature(&self) -> &Signature {
        &self.0
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::new_list(DataType::Float64, true))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let rows = args.number_rows;
        let columns = args.args.iter().map(|column| column.to_array(rows));
        let columns = columns.collect::<Result<Vec<_>>>()?;
        let block = columns[0].as_primitive::<Int64Type>().value(0) as usize;
        let lists = columns[1].as_list::<i32>();
        let calls = lists.values().as_primitive::<Int32Type>();
        let first = lists.value_offsets()[0] as usize;
        let width = lists.value_length(0) as usize;
        let of = PHENOTYPES.get().unwrap();
        let mut found = [vec![0.0; rows * of.count], vec![0.0; rows * of.count]];
        let mut tiles = [vec![0.0; rows * TILE], vec![0.0; rows * TILE]];
        // The first sample of these lists. If they are whole rows, there is only block 0.
        let start = block * BLOCK;
        for col in (0..width).step_by(TILE) {
            let cols = TILE.min(width - col);
            tile(&mut tiles, calls, rows, cols, |row| {
                first + row * width + col
            });
            let samples = (start + col) * of.count..(start + col + cols) * of.count;
            for (found, tile) in found.iter_mut().zip(&tiles) {
                add_gram(
                    found,
                    &tile[..rows * cols],
                    &of.values[samples.clone()],
                    cols,
                );
            }
        }
        let mut values = Vec::with_capacity(2 * rows * of.count);
        for row in 0..rows {
            for found in &found {
                values.extend_from_slice(&found[row * of.count..(row + 1) * of.count]);
            }
        }
        let offsets = OffsetBuffer::from_lengths(std::iter::repeat_n(2 * of.count, rows));
        let field = Field::new_list_field(DataType::Float64, true);
        let values = Arc::new(Float64Array::from(values));
        let lists = ListArray::new(field.into(), offsets, values, None);
        Ok(ColumnarValue::Array(Arc::new(lists)))
    }
}

/// The alternate alleles of some entries with 0 for a missing call, and 1 where it is missing. A row of a tile has the
/// entries of one sample, and `at` says where those of a variant start.
fn tile(
    [alleles, missing]: &mut [Vec<f64>; 2],
    calls: &arrow::array::Int32Array,
    rows: usize,
    cols: usize,
    at: impl Fn(usize) -> usize,
) {
    const SIDE: usize = 32;
    let (values, nulls) = (calls.values(), calls.nulls().unwrap().inner());
    for first in (0..rows).step_by(SIDE) {
        for from in (0..cols).step_by(SIDE) {
            for row in first..rows.min(first + SIDE) {
                let at = at(row);
                for col in from..cols.min(from + SIDE) {
                    let is_called = nulls.value(at + col);
                    let call = f64::from(values[at + col] >> 3);
                    alleles[col * rows + row] = if is_called { call } else { 0.0 };
                    missing[col * rows + row] = f64::from(u8::from(!is_called));
                }
            }
        }
    }
}
