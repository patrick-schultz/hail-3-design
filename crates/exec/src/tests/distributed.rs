//! Running as tasks gives what running in one process gives, also when workers are lost.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use arrow::array::{ArrayRef, Int64Array, RecordBatch};
use arrow::datatypes::{DataType, Field, Schema};
use arrow::ipc::reader::StreamReader;
use async_trait::async_trait;
use datafusion::catalog::{MemTable, TableProvider};
use datafusion::common::Result;
use datafusion::dataframe::DataFrame;
use datafusion::datasource::object_store::ObjectStoreUrl;
use datafusion::execution::TaskContext;
use datafusion::functions_aggregate::expr_fn::{count, max};
use datafusion::logical_expr::{Operator, scalar_subquery};
use datafusion::object_store::memory::InMemory;
use datafusion::object_store::path::Path;
use datafusion::object_store::{ObjectStore, ObjectStoreExt};
use datafusion::physical_expr::expressions::BinaryExpr;
use datafusion::physical_expr::{self, LexOrdering, PhysicalSortExpr};
use datafusion::physical_plan::ExecutionPlan;
use datafusion::physical_plan::aggregates::{
    AggregateExec, AggregateMode, GroupClusteringMode, PhysicalGroupBy,
};
use datafusion::physical_plan::filter::FilterExec;
use datafusion::physical_plan::sorts::sort_preserving_merge::SortPreservingMergeExec;
use datafusion::prelude::{ParquetReadOptions, SessionConfig, SessionContext, col, lit};
use futures::TryStreamExt;
use hail_core::hail2::MatrixTable;
use hail_core::testing::frames::{dataset, same};
use hail_core::testing::generated;
use hail_core::testing::hail2::{Method, pipeline, tracer};
use hail_core::testing::stored::denote;
use proptest::prelude::*;
use url::Url;

use super::source::five_by_four;
use super::stored::{PATH, block_on, engine_on, matrix_table, store, store_tables};
use crate::df_ext::Codec;
use crate::distributed::{Cluster, Executor, Task, TaskError, TaskOutput, execute};
use crate::engine::Engine;

/// What happens to an attempt at a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    Finishes,
    LostBefore,
    /// It leaves part of a file.
    LostWithin,
    /// It leaves a whole file that nobody was told of.
    LostAfter,
}

const FATES: [Fate; 4] = [
    Fate::Finishes,
    Fate::LostBefore,
    Fate::LostWithin,
    Fate::LostAfter,
];

/// Workers with a session of their own, which shares only the store with the driver's.
#[derive(Debug)]
struct Workers {
    engine: Engine,
    store: Arc<InMemory>,
    /// The fates of the first attempts. The later ones finish.
    fates: Vec<Fate>,
    begun: AtomicUsize,
    finished: Mutex<Vec<Task>>,
    /// The most rows in a batch that a task wrote.
    widest: AtomicUsize,
}

impl Workers {
    fn new(store: &Arc<InMemory>, fates: Vec<Fate>) -> Arc<Workers> {
        Arc::new(Workers {
            engine: engine_on(store, 7, 1000),
            store: Arc::clone(store),
            fates,
            begun: AtomicUsize::new(0),
            finished: Mutex::default(),
            widest: AtomicUsize::new(0),
        })
    }

    fn tasks(&self) -> Vec<Task> {
        self.finished.lock().unwrap().clone()
    }
}

#[async_trait]
impl Executor for Workers {
    fn workers(&self) -> usize {
        2
    }

    async fn run(&self, task: &Task) -> Result<TaskOutput, TaskError> {
        let begun = self.begun.fetch_add(1, Ordering::Relaxed);
        let fate = self.fates.get(begun).copied().unwrap_or(Fate::Finishes);
        let lost = || TaskError::Lost(format!("{fate:?}"));
        if fate == Fate::LostBefore {
            return Err(lost());
        }
        // A worker in another process gets it as text.
        let sent = serde_json::to_string(task).unwrap();
        let sent: Task = serde_json::from_str(&sent).unwrap();
        let written = self.engine.run_task(&sent).await?;
        let file = self.store.get(&task.output()).await.unwrap();
        let file = file.bytes().await.unwrap();
        assert_eq!(file.len() as u64, written.bytes);
        if fate == Fate::LostWithin {
            let part = file.slice(..file.len() / 2);
            self.store.put(&task.output(), part.into()).await.unwrap();
        }
        if fate != Fate::Finishes {
            return Err(lost());
        }
        for batch in StreamReader::try_new(&file[..], None).unwrap() {
            let rows = batch.unwrap().num_rows();
            self.widest.fetch_max(rows, Ordering::Relaxed);
        }
        // The attempt before this one was still running, and ends only now.
        if let Some(attempt) = task.attempt.checked_sub(1) {
            let late = Task {
                attempt,
                ..task.clone()
            };
            let other = file.slice(..file.len() / 2);
            self.store.put(&late.output(), other.into()).await.unwrap();
        }
        self.finished.lock().unwrap().push(task.clone());
        Ok(written)
    }
}

fn left_in(store: &InMemory, directory: &str) -> usize {
    let files = store.list(Some(&Path::parse(directory).unwrap()));
    block_on(files.try_collect::<Vec<_>>()).unwrap().len()
}

const SCRATCH: &str = "memory:///100%25 scratch";

#[test]
fn a_pipeline_gives_the_same_as_tasks() {
    let programs = generated(500, |c| {
        let dataset = dataset(c);
        let methods = if c.one_in(20) {
            tracer(0.5, 0.6)
        } else {
            pipeline(c, &dataset)
        };
        let mut fates = Vec::new();
        for _ in 0..c.below(4) {
            fates.push(*c.pick(&FATES));
        }
        (dataset, methods, fates)
    });
    let (ran, twice, refused) = (Cell::new(0), Cell::new(0), Cell::new(0));
    proptest!(ProptestConfig::with_cases(400), |(
        (dataset, methods, fates) in programs,
        files in 1..5_usize,
        partitions in 2..5_usize,
        batch_size in 1..4_usize,
    )| {
        let memory = Arc::new(InMemory::new());
        let alone = engine_on(&memory, partitions, batch_size);
        let stored = block_on(store(&alone, &dataset, files)).unwrap();
        let tables = block_on(store_tables(&alone, &dataset, files)).unwrap();
        let call = |mt: MatrixTable, method: &Method| method.in_tables(&tables).call(&mt).unwrap();
        let mt = methods.iter().fold(matrix_table(&stored), call);
        for table in [mt.rows(), mt.cols().unwrap()] {
            let action = table.collect();
            // A form that is not built is an error of the other suites.
            let Ok(expected) = block_on(alone.collect(&action)) else { continue };
            let expected = denote(&expected.batches, &expected.layout).unwrap();
            let workers = Workers::new(&memory, fates.clone());
            let engine = engine_on(&memory, partitions, batch_size)
                .with_workers(Arc::<Workers>::clone(&workers), SCRATCH)
                .unwrap();
            let found = block_on(engine.collect(&action)).map_err(|error| error.to_string());
            if let Err(error) = &found
                && error.contains("RepartitionExec in a plan that runs as tasks")
            {
                refused.set(refused.get() + 1);
                continue;
            }
            let found = found.and_then(|found| denote(&found.batches, &found.layout));
            let checked = found.and_then(|found| same(&expected, &found));
            prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
            let stages: BTreeSet<_> = workers.tasks().into_iter().map(|task| task.stage).collect();
            ran.set(ran.get() + usize::from(!stages.is_empty()));
            twice.set(twice.get() + usize::from(stages.len() > 1));
            // The settings of the driver reach the workers.
            prop_assert!(workers.widest.load(Ordering::Relaxed) <= batch_size);
            prop_assert_eq!(left_in(&memory, "100% scratch"), 0);
        }
    });
    let (ran, twice, refused) = (ran.get(), twice.get(), refused.get());
    assert!(
        ran > 150 && twice > 2 && refused < ran,
        "{ran} ran as tasks, {twice} had several stages, and {refused} were refused"
    );
}

/// The files of the rows are the tasks, and the driver reads the columns itself.
#[test]
fn the_tracer_is_one_task_for_each_file() {
    let memory = Arc::new(InMemory::new());
    let workers = Workers::new(&memory, vec![]);
    let engine = engine_on(&memory, 3, 2)
        .with_workers(Arc::<Workers>::clone(&workers), SCRATCH)
        .unwrap();
    let stored = block_on(store(&engine, &five_by_four(), 3)).unwrap();
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = tracer(0.01, 0.95).iter().fold(matrix_table(&stored), call);
    for table in [mt.rows(), mt.cols().unwrap()] {
        workers.finished.lock().unwrap().clear();
        block_on(engine.collect(&table.collect())).unwrap();
        let tasks = workers.tasks();
        let mut partitions: Vec<_> = tasks.iter().map(|task| task.partition).collect();
        partitions.sort_unstable();
        assert_eq!(partitions, [0, 1, 2]);
        assert!(tasks.iter().all(|task| task.stage == tasks[0].stage));
    }
}

/// A table `t` of one column `x`, whose partitions are these.
fn numbers(partitions: &[&[i64]]) -> SessionContext {
    let config = SessionConfig::new().with_target_partitions(partitions.len());
    let context = SessionContext::new_with_config(config);
    let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Int64, false)]));
    let batch = |numbers: &&[i64]| {
        let numbers = Arc::new(Int64Array::from(numbers.to_vec()));
        vec![RecordBatch::try_new(Arc::clone(&schema), vec![numbers]).unwrap()]
    };
    let table = MemTable::try_new(Arc::clone(&schema), partitions.iter().map(batch).collect());
    context
        .register_table("t", Arc::new(table.unwrap()))
        .unwrap();
    context
}

/// The rows of a query on [`numbers`], run as tasks, how many attempts that took, and how many files
/// it left.
fn as_tasks(
    context: &SessionContext,
    query: impl FnOnce(DataFrame) -> Result<DataFrame>,
    fates: Vec<Fate>,
) -> (Result<Vec<RecordBatch>>, usize, usize) {
    as_tasks_on(&Arc::new(InMemory::new()), context, query, fates)
}

fn as_tasks_on(
    memory: &Arc<InMemory>,
    context: &SessionContext,
    query: impl FnOnce(DataFrame) -> Result<DataFrame>,
    fates: Vec<Fate>,
) -> (Result<Vec<RecordBatch>>, usize, usize) {
    let plan = async {
        query(context.table("t").await?)?
            .create_physical_plan()
            .await
    };
    run_as_tasks(memory, context, plan, fates)
}

fn run_as_tasks(
    memory: &Arc<InMemory>,
    context: &SessionContext,
    plan: impl Future<Output = Result<Arc<dyn ExecutionPlan>>>,
    fates: Vec<Fate>,
) -> (Result<Vec<RecordBatch>>, usize, usize) {
    let workers = Workers::new(memory, fates);
    let store = ObjectStoreUrl::parse("memory:///").unwrap();
    context.register_object_store(store.as_ref(), Arc::<InMemory>::clone(memory));
    let cluster = Cluster {
        executor: Arc::<Workers>::clone(&workers),
        codec: Arc::new(Codec),
        store,
        scratch: Path::from("scratch"),
    };
    let result = block_on(async {
        execute(
            plan.await?,
            Arc::new(TaskContext::from(&context.state())),
            &cluster,
        )
        .await
    });
    let begun = workers.begun.load(Ordering::Relaxed);
    let left = left_in(memory, "scratch");
    (result.map(|partitions| partitions.concat()), begun, left)
}

fn column(batches: &[RecordBatch]) -> Vec<i64> {
    let column = |batch: &RecordBatch| {
        let values = batch.column(0).as_any().downcast_ref::<Int64Array>();
        values.unwrap().values().to_vec()
    };
    batches.iter().flat_map(column).collect()
}

#[test]
fn several_partitions_are_returned_in_order() {
    let context = numbers(&[&[3, 1], &[], &[2]]);
    let (rows, begun, _) = as_tasks(&context, |t| t.select([col("x") + lit(1)]), vec![]);
    assert_eq!(column(&rows.unwrap()), [4, 2, 3]);
    assert_eq!(begun, 3);
}

#[test]
fn one_partition_is_run_by_the_driver() {
    let context = numbers(&[&[3, 1]]);
    let (rows, begun, _) = as_tasks(&context, |t| t.sort_by(vec![col("x")]), vec![]);
    assert_eq!(column(&rows.unwrap()), [1, 3]);
    assert_eq!(begun, 0);
}

/// In one process an idle partition may read the files of another, which a task cannot know of.
#[test]
fn a_task_reads_only_its_own_files() {
    let memory = Arc::new(InMemory::new());
    let dataset = five_by_four();
    block_on(store(&engine_on(&memory, 3, 2), &dataset, 3)).unwrap();
    let context = numbers(&[&[], &[], &[]]);
    let options = context.state().config().options().clone();
    assert!(options.execution.enable_file_stream_work_stealing);
    let url = Url::parse("memory:///").unwrap();
    context.register_object_store(&url, Arc::<InMemory>::clone(&memory));
    let options = ParquetReadOptions::default();
    let table = block_on(context.read_parquet(format!("{PATH}/row/"), options)).unwrap();
    let rows = |_| table.select([col("\"row\"")]);
    let (rows, begun, _) = as_tasks_on(&memory, &context, rows, vec![]);
    assert_eq!(column(&rows.unwrap()), [0, 1, 2, 3, 4]);
    assert_eq!(begun, 3);
}

/// The stage of the subquery runs once, and each task of the other reads what it wrote.
#[test]
fn a_subquery_is_a_stage_of_its_own() {
    let context = numbers(&[&[3, 1], &[2, 4]]);
    let largest = block_on(context.table("t")).unwrap();
    let largest = largest.aggregate(vec![], vec![max(col("x"))]).unwrap();
    let largest = scalar_subquery(Arc::new(largest.into_unoptimized_plan()));
    let smaller = |t: DataFrame| t.filter(col("x").lt(largest));
    let (rows, begun, _) = as_tasks(&context, smaller, vec![]);
    assert_eq!(column(&rows.unwrap()), [3, 1, 2]);
    assert_eq!(begun, 4);
}

/// Runs one task at a time, and deletes the plan of a stage after its first task.
#[derive(Debug)]
struct DeletesPlans(Arc<Workers>);

#[async_trait]
impl Executor for DeletesPlans {
    fn workers(&self) -> usize {
        1
    }

    async fn run(&self, task: &Task) -> Result<TaskOutput, TaskError> {
        let written = self.0.run(task).await?;
        let plan = task.stage.clone().join("plan");
        self.0.store.delete(&plan).await.unwrap();
        // One that is run again shares nothing with the attempt before it.
        let again = Task {
            attempt: 1,
            ..task.clone()
        };
        let error = self.0.engine.run_task(&again).await.unwrap_err();
        assert!(error.to_string().contains("plan"), "{error}");
        Ok(written)
    }
}

#[test]
fn a_worker_reads_the_plan_of_a_stage_once() {
    let memory = Arc::new(InMemory::new());
    let workers = Workers::new(&memory, vec![]);
    let engine = engine_on(&memory, 3, 2)
        .with_workers(Arc::new(DeletesPlans(Arc::clone(&workers))), SCRATCH)
        .unwrap();
    let stored = block_on(store(&engine, &five_by_four(), 3)).unwrap();
    let action = matrix_table(&stored).rows().collect();
    let expected = block_on(engine_on(&memory, 3, 2).collect(&action)).unwrap();
    // The second run has another stage, with a plan of its own.
    for tasks in [3, 6] {
        let found = block_on(engine.collect(&action)).unwrap();
        assert_eq!(found.batches, expected.batches);
        assert_eq!(workers.tasks().len(), tasks);
    }
}

/// The groups by this column, above a merge by `x` of the even numbers below 100 and the odd ones.
/// Both columns are the same, which the plan knows only from its filter.
fn groups_above_a_merge(by: &str) -> Result<Vec<RecordBatch>> {
    let context = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(2));
    let fields = ["x", "y"].map(|name| Field::new(name, DataType::Int64, false));
    let schema = Arc::new(Schema::new(fields.to_vec()));
    let batch = |first: i64| {
        let x: Int64Array = (first..100).step_by(2).collect();
        let x: ArrayRef = Arc::new(x);
        vec![RecordBatch::try_new(Arc::clone(&schema), vec![Arc::clone(&x), x]).unwrap()]
    };
    let table = MemTable::try_new(Arc::clone(&schema), vec![batch(0), batch(1)]).unwrap();
    let table = table.with_sort_order(vec![vec![col("x").sort(true, false)]]);
    let scan = block_on(table.scan(&context.state(), None, &[], None)).unwrap();
    let column = |name| physical_expr::expressions::col(name, &schema).unwrap();
    let equal = Arc::new(BinaryExpr::new(column("x"), Operator::Eq, column("y")));
    let equal = Arc::new(FilterExec::try_new(equal, scan).unwrap());
    let order = LexOrdering::new([PhysicalSortExpr::new_default(column("x"))]).unwrap();
    let merged = Arc::new(SortPreservingMergeExec::new(order, equal));
    let groups = PhysicalGroupBy::new_single(vec![(column(by), by.into())]);
    let (one, input) = (AggregateMode::Single, Arc::clone(&schema));
    let groups = AggregateExec::try_new(one, groups, vec![], vec![], merged, input).unwrap();
    // It streams, so what is above it may rely on the order of the groups.
    assert_eq!(groups.group_clustering_mode(), &GroupClusteringMode::Full);
    let plan = async { Ok(Arc::new(groups) as _) };
    let (rows, begun, _) = run_as_tasks(&Arc::new(InMemory::new()), &context, plan, vec![]);
    assert_eq!(begun, 2);
    rows
}

#[test]
fn groups_above_an_exchange_stay_in_order_or_are_an_error() {
    let rows = groups_above_a_merge("x").unwrap();
    assert_eq!(column(&rows), (0..100).collect::<Vec<_>>());
    let error = groups_above_a_merge("y").unwrap_err().to_string();
    assert!(error.contains("an aggregate that streams"), "{error}");
}

/// The stage has no columns, only a number of rows.
#[test]
fn rows_without_columns_are_counted() {
    let context = numbers(&[&[3, 1], &[2]]);
    let query = |t: DataFrame| t.limit(0, Some(10))?.aggregate(vec![], vec![count(lit(1))]);
    let (rows, ..) = as_tasks(&context, query, vec![]);
    assert_eq!(column(&rows.unwrap()), [3]);
}

#[test]
fn a_task_that_always_loses_its_worker_fails() {
    let context = numbers(&[&[3, 1], &[2]]);
    let (rows, begun, left) = as_tasks(&context, Ok, vec![Fate::LostAfter; 100]);
    let error = rows.unwrap_err().to_string();
    assert!(error.contains("lost its worker 5 times"), "{error}");
    assert!(begun < 11, "{begun}");
    assert_eq!(left, 0);
}

#[test]
fn an_error_of_the_plan_is_raised_at_once() {
    let context = numbers(&[&[3, 0], &[3, 0]]);
    let (rows, begun, left) = as_tasks(&context, |t| t.select([lit(1) / col("x")]), vec![]);
    let error = rows.unwrap_err().to_string();
    assert!(error.contains("ivide by zero"), "{error}");
    assert!(begun < 3, "{begun}");
    assert_eq!(left, 0);
}

#[test]
fn an_operator_that_may_not_run_as_tasks_is_named() {
    let context = numbers(&[&[3, 1], &[2]]);
    let query = |t: DataFrame| t.aggregate(vec![col("x")], vec![count(lit(1))]);
    let (rows, begun, _) = as_tasks(&context, query, vec![]);
    let error = rows.unwrap_err().to_string();
    assert!(error.contains("RepartitionExec"), "{error}");
    assert_eq!(begun, 0);
}
