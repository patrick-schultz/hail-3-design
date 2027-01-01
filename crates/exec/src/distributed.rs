//! Running a physical plan as tasks, which workers run without sharing any memory.
//!
//! A plan is cut below each operator that merges partitions or moves rows between them. What is below
//! is a stage, and each of its partitions is a task, which writes its rows to files of its own in a
//! scratch directory: one, or one for each partition that the rows are moved to. A scan of those files
//! takes the place of the stage, and the plan goes on from there. The driver runs what is above the
//! last cut.
//!
//! The workers are an [`Executor`]. Those of [`processes`] are on this machine.
//!
//! Nothing here is specific to Hail. The functions and operators that DataFusion does not know are sent
//! by a codec that the caller gives.
//!
//! Not built yet: stages that run at the same time; several tasks at once in a worker; deleting the
//! scratch files of a run that is cancelled.

pub mod processes;

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::io::ErrorKind;
use std::mem::take;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use arrow::array::RecordBatch;
use arrow::compute::BatchCoalescer;
use arrow::datatypes::{Schema, SchemaRef};
use arrow::ipc::writer::StreamWriter;
use async_trait::async_trait;
use datafusion::common::config::ConfigOptions;
use datafusion::common::{DataFusionError, JoinType, Result, exec_err, not_impl_err};
use datafusion::datasource::listing::PartitionedFile;
use datafusion::datasource::object_store::ObjectStoreUrl;
use datafusion::datasource::physical_plan::{ArrowSource, FileGroup, FileScanConfigBuilder};
use datafusion::datasource::source::DataSourceExec;
use datafusion::execution::TaskContext;
use datafusion::logical_expr::physical_planning_context::ScalarSubqueryResults;
use datafusion::object_store::buffered::BufWriter;
use datafusion::object_store::local::LocalFileSystem;
use datafusion::object_store::path::Path;
use datafusion::object_store::{ObjectStore, ObjectStoreExt};
use datafusion::physical_expr::PhysicalExpr;
use datafusion::physical_plan::aggregates::AggregateExec;
use datafusion::physical_plan::buffer::BufferExec;
use datafusion::physical_plan::coalesce_partitions::CoalescePartitionsExec;
use datafusion::physical_plan::coop::CooperativeExec;
use datafusion::physical_plan::empty::EmptyExec;
use datafusion::physical_plan::filter::FilterExec;
use datafusion::physical_plan::joins::{
    CrossJoinExec, HashJoinExec, NestedLoopJoinExec, PartitionMode, SortMergeJoinExec,
};
use datafusion::physical_plan::metrics::Time;
use datafusion::physical_plan::placeholder_row::PlaceholderRowExec;
use datafusion::physical_plan::projection::ProjectionExec;
use datafusion::physical_plan::repartition::{BatchPartitioner, RepartitionExec};
use datafusion::physical_plan::scalar_subquery::{ScalarSubqueryExec, ScalarSubqueryLink};
use datafusion::physical_plan::sorts::sort::SortExec;
use datafusion::physical_plan::sorts::sort_preserving_merge::SortPreservingMergeExec;
use datafusion::physical_plan::unnest::UnnestExec;
use datafusion::physical_plan::windows::{BoundedWindowAggExec, WindowAggExec};
use datafusion::physical_plan::{
    ExecutionPlan, ExecutionPlanProperties, collect_partitioned, replace_children_if_necessary,
};
use datafusion::prelude::{SessionConfig, SessionContext};
use datafusion_proto::bytes::{
    physical_plan_from_bytes_with_proto_converter, physical_plan_to_bytes_with_extension_codec,
};
use datafusion_proto::physical_plan::{
    DefaultPhysicalProtoConverter, PhysicalExtensionCodec, PhysicalPlanDecodeContext,
    PhysicalProtoConverterExtension,
};
use datafusion_proto::protobuf::{PhysicalExprNode, PhysicalPlanNode};
use futures::future::BoxFuture;
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

/// How often a task is started before its action fails.
const ATTEMPTS: usize = 5;

const PLAN: &str = "plan";
const SETTINGS: &str = "settings.json";

/// An attempt at one partition of a stage. It says where everything else is, so it is small.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    /// The URL of the object store.
    pub store: String,
    /// The directory of the stage, which holds its plan and what its tasks write.
    #[serde(with = "path")]
    pub stage: Path,
    pub partition: usize,
    pub attempt: usize,
}

impl Task {
    /// The file it writes for a partition that reads it. No two attempts write the same one, so an
    /// attempt that was given up on can still be running.
    pub fn output(&self, to: usize) -> Path {
        let name = format!("{}-{}-{to}.arrow", self.partition, self.attempt);
        self.stage.clone().join(name)
    }
}

/// A path is sent as it is, which `Path::from` would escape again.
mod path {
    use super::Path;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(path: &Path, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(path.as_ref())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Path, D::Error> {
        Path::parse(String::deserialize(from)?).map_err(D::Error::custom)
    }
}

/// What a worker says of a task it finished.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskOutput {
    /// The size of each file. There is none for a partition that gets no rows, which has size 0.
    pub bytes: Vec<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum TaskError {
    /// The worker is gone, and nobody knows how far it came. The task is run again.
    #[error("a worker was lost: {0}")]
    Lost(String),
    /// The plan raised an error, as it would again.
    #[error(transparent)]
    Failed(#[from] DataFusionError),
}

/// Runs tasks, each on some [`Worker`].
#[async_trait]
pub trait Executor: fmt::Debug + Send + Sync {
    /// How many tasks run at once.
    fn workers(&self) -> usize;

    async fn run(&self, task: &Task) -> Result<TaskOutput, TaskError>;
}

/// Where tasks run, and what they need.
#[derive(Clone, Debug)]
pub struct Cluster {
    pub executor: Arc<dyn Executor>,
    /// Sends the functions that a session does not have by name, and the caller's operators. It has to
    /// refuse one whose partitions share anything while they run.
    pub codec: Arc<dyn PhysicalExtensionCodec>,
    pub store: ObjectStoreUrl,
    /// A directory in the store that every worker can reach. A run deletes what it wrote there.
    pub scratch: Path,
}

/// The partitions of a plan, which are those that running it in this process gives.
pub async fn execute(
    plan: Arc<dyn ExecutionPlan>,
    context: Arc<TaskContext>,
    cluster: &Cluster,
) -> Result<Vec<Vec<RecordBatch>>> {
    let run = Run {
        store: context.runtime_env().object_store(&cluster.store)?,
        directory: cluster
            .scratch
            .clone()
            .join(uuid::Uuid::new_v4().to_string()),
        stages: AtomicUsize::new(0),
        context,
        cluster,
    };
    let result = run.all(plan).await;
    let cleaned = run.clean().await;
    let result = result?;
    cleaned?;
    Ok(result)
}

/// What runs tasks in a worker. It keeps the last plan it decoded, since the tasks of a stage share
/// one, and a plan lists the files of all of them. So those tasks also share the values of its scalar
/// subqueries, as partitions in one process do.
pub struct Worker {
    /// Its functions are those of the driver's session. Its settings are not used.
    session: SessionContext,
    codec: Arc<dyn PhysicalExtensionCodec>,
    kept: Mutex<Option<Kept>>,
}

#[derive(Clone)]
struct Kept {
    stage: Path,
    /// Another attempt decodes the plan again, so no partition of a plan is run twice.
    attempt: usize,
    plan: Arc<dyn ExecutionPlan>,
    context: Arc<TaskContext>,
}

impl fmt::Debug for Worker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Worker({})", self.session.session_id())
    }
}

impl Worker {
    pub fn new(session: SessionContext, codec: Arc<dyn PhysicalExtensionCodec>) -> Worker {
        Worker {
            session,
            codec,
            kept: Mutex::default(),
        }
    }

    pub async fn run(&self, task: &Task) -> Result<TaskOutput> {
        let store = ObjectStoreUrl::parse(&task.store)?;
        let store = self.session.runtime_env().object_store(&store)?;
        let Kept { plan, context, .. } = self.plan(task, store.as_ref()).await?;
        let Some(exchange) = plan.downcast_ref::<RepartitionExec>() else {
            let mut rows = plan.execute(task.partition, context)?;
            let mut file = Output::new(store, task.output(0));
            while let Some(batch) = rows.try_next().await? {
                file.write(&batch).await?;
            }
            let bytes = vec![file.finish().await?];
            return Ok(TaskOutput { bytes });
        };
        let batch_size = context.session_config().batch_size();
        let mut rows = exchange.input().execute(task.partition, context)?;
        let schema = rows.schema();
        let partitioning = exchange.partitioning().clone();
        let mut outputs: Vec<_> = (0..partitioning.partition_count())
            .map(|to| {
                let file = Output::new(Arc::clone(&store), task.output(to));
                Gathered::new(file, Arc::clone(&schema), batch_size)
            })
            .collect();
        let tasks = partitions(exchange.input());
        let mut partitioner =
            BatchPartitioner::try_new(partitioning, Time::new(), task.partition, tasks)?;
        while let Some(batch) = rows.try_next().await? {
            for part in partitioner.partition_iter(batch)? {
                let (to, batch) = part?;
                outputs[to].write(batch).await?;
            }
        }
        let mut bytes = Vec::new();
        for output in outputs {
            bytes.push(output.finish().await?);
        }
        Ok(TaskOutput { bytes })
    }

    fn kept(&self) -> MutexGuard<'_, Option<Kept>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The plan of a task's stage, with the settings to run it with.
    async fn plan(&self, task: &Task, store: &dyn ObjectStore) -> Result<Kept> {
        let kept = self.kept().clone();
        if let Some(kept) = kept
            && (&kept.stage, kept.attempt) == (&task.stage, task.attempt)
        {
            return Ok(kept);
        }
        let read = async |name| {
            store
                .get(&task.stage.clone().join(name))
                .await?
                .bytes()
                .await
        };
        let settings: HashMap<String, String> = serde_json::from_slice(&read(SETTINGS).await?)
            .map_err(|error| DataFusionError::External(Box::new(error)))?;
        let settings = SessionConfig::from(ConfigOptions::from_string_hash_map(&settings)?);
        let context = TaskContext::from(&self.session.state()).with_session_config(settings);
        let codec = self.codec.as_ref();
        let sent = read(PLAN).await?;
        let received = &Received::default();
        let plan = physical_plan_from_bytes_with_proto_converter(&sent, &context, codec, received)?;
        let kept = Kept {
            stage: task.stage.clone(),
            attempt: task.attempt,
            plan,
            context: Arc::new(context),
        };
        *self.kept() = Some(kept.clone());
        Ok(kept)
    }
}

/// A file of batches, which starts with the first one.
struct Output {
    file: BufWriter,
    writer: Option<StreamWriter<Vec<u8>>>,
    bytes: u64,
}

impl Output {
    fn new(store: Arc<dyn ObjectStore>, path: Path) -> Output {
        Output {
            file: BufWriter::new(store, path),
            writer: None,
            bytes: 0,
        }
    }

    async fn write(&mut self, batch: &RecordBatch) -> Result<()> {
        let writer = match &mut self.writer {
            Some(writer) => writer,
            none => none.insert(StreamWriter::try_new(Vec::new(), &batch.schema())?),
        };
        writer.write(batch)?;
        let written = take(writer.get_mut());
        self.put(written).await
    }

    async fn put(&mut self, written: Vec<u8>) -> Result<()> {
        self.bytes += written.len() as u64;
        Ok(self.file.put(written.into()).await?)
    }

    /// The size of the file, or 0 if there is none.
    async fn finish(mut self) -> Result<u64> {
        if let Some(writer) = self.writer.take() {
            self.put(writer.into_inner()?).await?;
            self.file.shutdown().await?;
        }
        Ok(self.bytes)
    }
}

/// A file of the rows that a task moves to one partition. Each batch has few of them, so they are put
/// together again.
struct Gathered {
    rows: BatchCoalescer,
    file: Output,
}

impl Gathered {
    fn new(file: Output, schema: SchemaRef, batch_size: usize) -> Gathered {
        let rows = BatchCoalescer::new(schema, batch_size);
        Gathered { rows, file }
    }

    async fn write(&mut self, batch: RecordBatch) -> Result<()> {
        self.rows.push_batch(batch)?;
        while let Some(batch) = self.rows.next_completed_batch() {
            self.file.write(&batch).await?;
        }
        Ok(())
    }

    async fn finish(mut self) -> Result<u64> {
        self.rows.finish_buffered_batch()?;
        while let Some(batch) = self.rows.next_completed_batch() {
            self.file.write(&batch).await?;
        }
        self.file.finish().await
    }
}

struct Run<'a> {
    cluster: &'a Cluster,
    context: Arc<TaskContext>,
    store: Arc<dyn ObjectStore>,
    /// The scratch directory of this run alone.
    directory: Path,
    /// How many stages have started.
    stages: AtomicUsize,
}

impl Run<'_> {
    async fn all(&self, plan: Arc<dyn ExecutionPlan>) -> Result<Vec<Vec<RecordBatch>>> {
        let mut plan = self.run_stages(plan, None).await?;
        // The driver runs one partition by itself. Several are as many tasks.
        if partitions(&plan) > 1 {
            plan = self.stage(&plan, None).await?;
        }
        collect_partitioned(plan, Arc::clone(&self.context)).await
    }

    /// The plan with each stage below it run, and replaced by a scan of what it wrote. The values
    /// that the expressions of the plan may use are those of `values`.
    fn run_stages<'b>(
        &'b self,
        plan: Arc<dyn ExecutionPlan>,
        values: Option<&'b ScalarSubqueryExec>,
    ) -> BoxFuture<'b, Result<Arc<dyn ExecutionPlan>>> {
        Box::pin(async move {
            if let Some(node) = plan.downcast_ref::<ScalarSubqueryExec>() {
                let mut subqueries = Vec::new();
                for ScalarSubqueryLink { plan, index } in node.subqueries().iter().cloned() {
                    let plan = self.run_stages(plan, None).await?;
                    subqueries.push(ScalarSubqueryLink { plan, index });
                }
                let input = Arc::clone(node.input());
                let node = with_values(input, subqueries, node);
                let input = self.run_stages(Arc::clone(node.input()), Some(&node));
                let input = input.await?;
                let subqueries = node.subqueries().to_vec();
                let plan: Arc<dyn ExecutionPlan> = Arc::new(with_values(input, subqueries, &node));
                return Ok(plan);
            }
            let mut children = Vec::new();
            for child in plan.children() {
                children.push(self.run_stages(Arc::clone(child), values).await?);
            }
            let merges =
                plan.is::<CoalescePartitionsExec>() || plan.is::<SortPreservingMergeExec>();
            if merges && partitions(&children[0]) > 1 {
                children[0] = self.stage(&children[0], values).await?;
            }
            let above = replace_children_if_necessary(Arc::clone(&plan), children)?;
            if above.is::<RepartitionExec>() {
                let moved = self.stage(&above, values).await?;
                // A partition that reads the rows of several tasks has to put them in order again.
                return in_order_of(moved, &above);
            }
            // Other operators give rows in the order they get them. This one does so only if it can
            // tell that its groups are in order. A merge knows by what it merges, and no longer what
            // the stage knew of its rows.
            let groups = |plan: &Arc<dyn ExecutionPlan>| {
                let aggregate = plan.downcast_ref::<AggregateExec>();
                aggregate.map(|aggregate| aggregate.group_clustering_mode().clone())
            };
            if groups(&above) != groups(&plan) {
                return in_order_of(above, &plan);
            }
            Ok(above)
        })
    }

    /// Run every partition of a plan as a task, or of its input if the plan is an exchange. The result
    /// scans what they wrote, and has the partitions of the plan in the same order.
    async fn stage(
        &self,
        plan: &Arc<dyn ExecutionPlan>,
        values: Option<&ScalarSubqueryExec>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let codec = self.cluster.codec.as_ref();
        let exchange = plan.downcast_ref::<RepartitionExec>();
        let input = exchange.map_or(plan, RepartitionExec::input);
        // A plan is not complete without the values that its expressions use, so each worker
        // computes them again.
        let mut sent: Arc<dyn ExecutionPlan> = match values {
            Some(node) => Arc::new(with_values(
                Arc::clone(input),
                node.subqueries().to_vec(),
                node,
            )),
            None => Arc::clone(input),
        };
        runs_as_tasks(&sent, codec)?;
        if exchange.is_some() {
            sent = replace_children_if_necessary(Arc::clone(plan), vec![sent])?;
        }

        let number = self.stages.fetch_add(1, Ordering::Relaxed);
        let stage = self.directory.clone().join(number.to_string());
        let sent = physical_plan_to_bytes_with_extension_codec(sent, codec)?;
        self.store
            .put(&stage.clone().join(PLAN), sent.into())
            .await?;
        let settings = serde_json::to_vec(&self.settings())
            .map_err(|error| DataFusionError::External(Box::new(error)))?;
        self.store
            .put(&stage.clone().join(SETTINGS), settings.into())
            .await?;

        // Taken in the order they end, since a worker would otherwise wait for an earlier task.
        let tasks = (0..partitions(input)).map(|partition| self.task(&stage, partition));
        let files = stream::iter(tasks).buffer_unordered(self.cluster.executor.workers().max(1));
        let mut files: Vec<(usize, Vec<PartitionedFile>)> = files.try_collect().await?;
        files.sort_by_key(|(partition, _)| *partition);
        let mut groups = vec![Vec::new(); partitions(plan)];
        for (partition, files) in files {
            for (to, file) in files.into_iter().enumerate() {
                if file.object_meta.size > 0 {
                    let to = if exchange.is_some() { to } else { partition };
                    groups[to].push(file);
                }
            }
        }

        let source = Arc::new(ArrowSource::new_stream_file_source(plan.schema()));
        // A task writes its rows in the order it gives them. DataFusion does not take that for an order
        // of a partition that has several files.
        let order = plan.output_ordering().cloned();
        let scan = FileScanConfigBuilder::new(self.cluster.store.clone(), source)
            .with_output_ordering(order.into_iter().collect())
            .with_file_groups(groups.into_iter().map(FileGroup::new).collect())
            .build();
        Ok(DataSourceExec::from_data_source(scan))
    }

    /// Run one partition of a stage, on another worker each time one is lost. The files that count
    /// are those of the attempt that finished.
    async fn task(&self, stage: &Path, partition: usize) -> Result<(usize, Vec<PartitionedFile>)> {
        let mut lost = String::new();
        for attempt in 0..ATTEMPTS {
            let task = Task {
                store: self.cluster.store.as_str().into(),
                stage: stage.clone(),
                partition,
                attempt,
            };
            match self.cluster.executor.run(&task).await {
                Ok(written) => {
                    let files = written.bytes.into_iter().enumerate().map(|(to, bytes)| {
                        let mut file = PartitionedFile::new("", bytes);
                        // `new` would escape the path again.
                        file.object_meta.location = task.output(to);
                        file
                    });
                    return Ok((partition, files.collect()));
                }
                Err(TaskError::Lost(why)) => lost = why,
                Err(TaskError::Failed(error)) => return Err(error),
            }
        }
        exec_err!("a task lost its worker {ATTEMPTS} times, and the last time {lost}")
    }

    /// The settings of the driver's session, such as the size of a batch.
    fn settings(&self) -> HashMap<String, String> {
        let mut options = ConfigOptions::clone(self.context.session_config().options());
        // A partition reads its own files only, since no task sees what the others have read.
        options.execution.enable_file_stream_work_stealing = false;
        // A hash join would wait for what the other partitions know of its keys. The first setting
        // stands for all of its kind, and a worker that reads it after the second would set that too.
        options.optimizer.enable_dynamic_filter_pushdown = false;
        options.optimizer.enable_join_dynamic_filter_pushdown = false;
        let entries = options.entries().into_iter();
        entries
            .filter_map(|entry| Some((entry.key, entry.value?)))
            .collect()
    }

    async fn clean(&self) -> Result<()> {
        delete(&self.cluster.store, self.store.as_ref(), &self.directory).await
    }
}

/// Delete a directory and all that is in it, if it is there.
pub(crate) async fn delete(
    url: &ObjectStoreUrl,
    store: &dyn ObjectStore,
    directory: &Path,
) -> Result<()> {
    // The local store does not list the file that a lost worker was writing, nor directories.
    if *url == ObjectStoreUrl::local_filesystem() {
        let directory = LocalFileSystem::new().path_to_filesystem(directory)?;
        return match tokio::fs::remove_dir_all(directory).await {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    }
    let files = store.list(Some(directory));
    let files = files.map_ok(|file| file.location).boxed();
    let deleted = store.delete_stream(files);
    deleted.try_for_each(|_| async { Ok(()) }).await?;
    Ok(())
}

/// The rows of a plan, with those of each partition in the order that another plan promised.
fn in_order_of(
    rows: Arc<dyn ExecutionPlan>,
    promised: &Arc<dyn ExecutionPlan>,
) -> Result<Arc<dyn ExecutionPlan>> {
    let Some(order) = promised.output_ordering() else {
        return Ok(rows);
    };
    let known = rows.equivalence_properties();
    if known.ordering_satisfy(order.clone())? {
        return Ok(rows);
    }
    let sorted = SortExec::new(order.clone(), rows);
    Ok(Arc::new(sorted.with_preserve_partitioning(true)))
}

fn partitions(plan: &Arc<dyn ExecutionPlan>) -> usize {
    plan.output_partitioning().partition_count()
}

/// `input` below the values of `node`, which are computed by `subqueries`.
fn with_values(
    input: Arc<dyn ExecutionPlan>,
    subqueries: Vec<ScalarSubqueryLink>,
    node: &ScalarSubqueryExec,
) -> ScalarSubqueryExec {
    ScalarSubqueryExec::new(input, subqueries, node.results().clone())
}

/// Reads a plan that was sent. DataFusion does not tell a codec which subqueries the operator it reads
/// can use, so this remembers them, for the codec's own expressions.
#[derive(Default)]
struct Received {
    subqueries: RefCell<Option<ScalarSubqueryResults>>,
}

impl PhysicalProtoConverterExtension for Received {
    fn proto_to_execution_plan(
        &self,
        sent: &PhysicalPlanNode,
        decoding: &PhysicalPlanDecodeContext<'_>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let these = decoding.scalar_subquery_results().cloned();
        let others = self.subqueries.replace(these);
        let plan = self.default_proto_to_execution_plan(sent, decoding);
        self.subqueries.replace(others);
        plan
    }

    fn proto_to_physical_expr(
        &self,
        sent: &PhysicalExprNode,
        input: &Schema,
        decoding: &PhysicalPlanDecodeContext<'_>,
    ) -> Result<Arc<dyn PhysicalExpr>> {
        let known = decoding.scalar_subquery_results().cloned();
        match known.or_else(|| self.subqueries.borrow().clone()) {
            Some(results) => {
                let decoding = decoding.with_scalar_subquery_results(results);
                self.default_proto_to_physical_expr(sent, input, &decoding)
            }
            None => self.default_proto_to_physical_expr(sent, input, decoding),
        }
    }

    fn execution_plan_to_proto(
        &self,
        plan: &Arc<dyn ExecutionPlan>,
        codec: &dyn PhysicalExtensionCodec,
    ) -> Result<PhysicalPlanNode> {
        DefaultPhysicalProtoConverter {}.execution_plan_to_proto(plan, codec)
    }

    fn physical_expr_to_proto(
        &self,
        expr: &Arc<dyn PhysicalExpr>,
        codec: &dyn PhysicalExtensionCodec,
    ) -> Result<PhysicalExprNode> {
        DefaultPhysicalProtoConverter {}.physical_expr_to_proto(expr, codec)
    }
}

/// Whether a partition of this plan is the same if no other partition runs with it.
fn runs_as_tasks(plan: &Arc<dyn ExecutionPlan>, codec: &dyn PhysicalExtensionCodec) -> Result<()> {
    let known = plan.is::<DataSourceExec>()
        || plan.is::<EmptyExec>()
        || plan.is::<PlaceholderRowExec>()
        || plan.is::<ProjectionExec>()
        || plan.is::<FilterExec>()
        || plan.is::<UnnestExec>()
        || plan.is::<AggregateExec>()
        || plan.is::<SortExec>()
        || plan.is::<WindowAggExec>()
        || plan.is::<BoundedWindowAggExec>()
        || plan.is::<CoalescePartitionsExec>()
        || plan.is::<SortPreservingMergeExec>()
        || plan.is::<ScalarSubqueryExec>()
        || plan.is::<BufferExec>()
        || plan.is::<CooperativeExec>()
        || joins_as_tasks(plan);
    let is_sent = || {
        let converter = DefaultPhysicalProtoConverter {};
        codec.try_encode(Arc::clone(plan), &mut vec![], &converter)
    };
    if !known && is_sent().is_err() {
        let how = plan.downcast_ref::<HashJoinExec>().map(|join| {
            let (how, mode) = (join.join_type(), join.partition_mode());
            format!(" ({how}, {mode:?})")
        });
        let how = how.unwrap_or_default();
        return not_impl_err!("{}{how} in a plan that runs as tasks", plan.name());
    }
    let mut inputs = plan.children().into_iter();
    inputs.try_for_each(|input| runs_as_tasks(input, codec))
}

/// Whether this is a join where a partition has every row that could match its own. Either both sides
/// have the same partitions, or each has all of the left side. Then the rows of the left side that
/// nothing matched may not be asked for, since the last partition to end returns them for all.
fn joins_as_tasks(plan: &Arc<dyn ExecutionPlan>) -> bool {
    let of_right = |how: &JoinType| {
        use JoinType::{Inner, Right, RightAnti, RightMark, RightSemi};
        matches!(how, Inner | Right | RightSemi | RightAnti | RightMark)
    };
    if let Some(join) = plan.downcast_ref::<HashJoinExec>() {
        return match join.partition_mode() {
            PartitionMode::Partitioned => !join.null_aware,
            PartitionMode::CollectLeft => of_right(join.join_type()),
            PartitionMode::Auto => false,
        };
    }
    if let Some(join) = plan.downcast_ref::<NestedLoopJoinExec>() {
        return of_right(join.join_type());
    }
    plan.is::<SortMergeJoinExec>() || plan.is::<CrossJoinExec>()
}
