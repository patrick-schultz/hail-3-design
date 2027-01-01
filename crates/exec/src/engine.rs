//! Planning an action, and running its plans.
//!
//! Not built yet: the report after a run, a result that is not held in memory, and the model as a
//! second backend. A run is cancelled by dropping its future.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use arrow::array::RecordBatch;
use datafusion::common::{DataFusionError, Result as DfResult, internal_err};
use datafusion::dataframe::DataFrame;
use datafusion::datasource::listing::ListingTableUrl;
use datafusion::execution::SessionStateBuilder;
use datafusion::object_store::ObjectStore;
use datafusion::physical_optimizer::optimizer::PhysicalOptimizer;
use datafusion::physical_plan::{ExecutionPlan, displayable};
use datafusion::prelude::{SessionConfig, SessionContext};
use hail_core::frames::{Action, FrameError, FrameKind, ScheduledAction};
use hail_core::layout::Layout;
use hail_core::restrict::restrict;
use hail_core::schedule::{Limits, ScheduleError, schedule};

use crate::df_ext::{
    BufferLastMerge, Codec, ColumnsFirst, ENTRIES_IN_A_BATCH, MergeSorted, NumberParametersLast,
    Planner, Scratch, register,
};
use crate::distributed::processes::answer;
use crate::distributed::{Cluster, Executor, Task, TaskOutput, Worker, delete, execute};
use crate::lower::{Filled, LowerError, Lowered, Step, lower};
use crate::storage::{Datasets, NewDataset, StorageError, StoredDataset, Stores, directory, write};

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error(transparent)]
    Restrict(#[from] FrameError),
    #[error(transparent)]
    Schedule(#[from] ScheduleError),
    #[error(transparent)]
    Lower(#[from] LowerError),
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Run(#[from] DataFusionError),
}

/// What an action returns: rows in the order of its coordinates, with the columns of its layout.
#[derive(Clone, Debug)]
pub struct Output {
    pub layout: Layout,
    pub batches: Vec<RecordBatch>,
}

/// Every stage of a query, as text.
#[derive(Clone, Debug)]
pub struct Explanation {
    /// The frames as the front end wrote them.
    pub frames: String,
    pub restricted: String,
    pub scheduled: String,
    /// A DataFusion plan for each materialized frame, and then one for the result.
    pub logical: String,
    /// The same plans, as DataFusion runs them.
    pub physical: Option<String>,
}

/// Plans under the names that later ones read them by.
fn titled(plans: impl IntoIterator<Item = String>) -> String {
    let mut plans: Vec<String> = plans.into_iter().collect();
    let last = plans.len() - 1;
    for (i, plan) in plans.iter_mut().enumerate() {
        let title = match i == last {
            true => "result".to_string(),
            false => format!("materialized_{i}"),
        };
        *plan = format!("{title}:\n{}", plan.trim_end());
    }
    plans.join("\n\n")
}

/// A session, which runs in this process unless it is given workers. Paths are of the local file
/// system, unless a store is added for others.
pub struct Engine {
    context: SessionContext,
    /// The number of partitions and of workers here are not used.
    limits: Limits,
    cluster: Option<Cluster>,
    /// Where a run stores tiles, if that is not the directory of the system for temporary files.
    scratch: Option<ListingTableUrl>,
    /// Runs the tasks of other engines.
    worker: Arc<Worker>,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Engine({})", self.context.session_id())
    }
}

impl Engine {
    /// The settings that our partitions need are made here, whatever `config` says of them. A plan
    /// has the batch size of `config`, or a smaller one if its rows are wide.
    pub fn new(mut config: SessionConfig) -> Engine {
        let options = config.options_mut();
        options.optimizer.enable_round_robin_repartition = false;
        options.optimizer.preserve_file_partitions = 1;
        options.optimizer.subset_repartition_threshold = 1;
        options.optimizer.prefer_hash_join = false;
        options.execution.enable_file_stream_work_stealing = false;
        let rows_in_a_batch = config.batch_size();
        let mut rules = PhysicalOptimizer::new().rules;
        rules.insert(0, Arc::new(NumberParametersLast));
        rules.insert(1, Arc::new(ColumnsFirst));
        rules.insert(2, Arc::new(MergeSorted { rows_in_a_batch }));
        rules.push(Arc::new(BufferLastMerge));
        let state = SessionStateBuilder::new()
            .with_config(config)
            .with_default_features()
            .with_physical_optimizer_rules(rules)
            .with_query_planner(Arc::new(Planner))
            .build();
        let context = SessionContext::new_with_state(state);
        register(&context);
        let worker = Arc::new(Worker::new(context.clone(), Arc::new(Codec)));
        Engine {
            context,
            limits: Limits::default(),
            cluster: None,
            scratch: None,
            worker,
        }
    }

    /// The most bytes of a table that is held in memory as a whole. A larger one is joined.
    #[must_use]
    pub fn with_max_small(mut self, bytes: u64) -> Engine {
        self.limits.max_small = bytes;
        self
    }

    /// The most bytes of a result that a task may hold. A larger product is computed in boxes, from tiles that
    /// are stored in the scratch directory.
    #[must_use]
    pub fn with_max_held(mut self, bytes: u64) -> Engine {
        self.limits.max_held = bytes;
        self
    }

    /// The rows and columns of a tile.
    #[must_use]
    pub fn with_tile(mut self, size: [usize; 2]) -> Engine {
        self.limits.tile = size;
        self
    }

    /// The blocks in a box of a product: along its first set of columns, along the other, and strips.
    #[must_use]
    pub fn with_product_box(mut self, size: [usize; 3]) -> Engine {
        self.limits.product_box = size;
        self
    }

    /// Store tiles in this directory. A run deletes what it wrote there.
    pub fn with_scratch(mut self, scratch: &str) -> Result<Engine, StorageError> {
        self.scratch = Some(directory(scratch)?);
        Ok(self)
    }

    /// Run plans as tasks of this executor, which exchange files in a scratch directory and store tiles
    /// there. Every worker has to reach it, and the datasets, by the same paths.
    pub fn with_workers(
        mut self,
        executor: Arc<dyn Executor>,
        scratch: &str,
    ) -> Result<Engine, StorageError> {
        let scratch = directory(scratch)?;
        self.cluster = Some(Cluster {
            executor,
            codec: Arc::new(Codec),
            store: scratch.object_store(),
            scratch: scratch.prefix().clone(),
        });
        self.scratch = Some(scratch);
        Ok(self)
    }

    /// Run a task that another engine made. It needs the stores of that engine, and none of its
    /// settings.
    pub async fn run_task(&self, task: &Task) -> DfResult<TaskOutput> {
        self.worker.run(task).await
    }

    /// What a worker process does with a line it reads, which is a task as [`Engine::run_task`] takes
    /// it. The result is the line to write back.
    pub async fn answer(&self, line: &str) -> String {
        answer(line, Arc::clone(&self.worker)).await
    }

    /// Read and write the URLs that start with this one in `store`.
    #[must_use]
    pub fn with_store(self, url: &url::Url, store: Arc<dyn ObjectStore>) -> Engine {
        self.context.register_object_store(url, store);
        self
    }

    pub async fn open(&self, path: &str) -> Result<StoredDataset, StorageError> {
        StoredDataset::open(self, path).await
    }

    pub async fn write(&self, path: &str, dataset: &NewDataset) -> Result<(), StorageError> {
        write(self, path, dataset).await
    }

    /// Plan an action on stored datasets, and run it.
    pub async fn collect(&self, action: &Action) -> Result<Output, EngineError> {
        let lowered = self.lower(action).await?;
        let batches = self.run(&lowered).await?;
        let layout = lowered.layout;
        Ok(Output { layout, batches })
    }

    /// The plans of an action on stored datasets.
    pub async fn lower(&self, action: &Action) -> Result<Lowered, EngineError> {
        let (scheduled, datasets) = self.schedule(action).await?;
        Ok(lower(&scheduled, &datasets).map_err(PlanError::from)?)
    }

    /// What each pass makes of an action on stored datasets. The physical plans are made only if they are
    /// asked for, because that runs every materialized frame.
    pub async fn explain(
        &self,
        action: &Action,
        physical: bool,
    ) -> Result<Explanation, EngineError> {
        let restricted = restrict(action).map_err(PlanError::from)?;
        let (scheduled, datasets) = self.schedule(action).await?;
        let lowered = lower(&scheduled, &datasets).map_err(PlanError::from)?;
        let steps = lowered.materialized.iter().map(|(step, _)| step);
        let steps = steps.chain([&lowered.action]);
        let logical = titled(steps.map(|step| step.plan.display_indent().to_string()));
        let physical = match physical {
            true => {
                let plans = self.physical_plans(&lowered).await?;
                let plans = plans
                    .iter()
                    .map(|plan| displayable(plan.as_ref()).indent(false).to_string());
                Some(titled(plans))
            }
            false => None,
        };
        Ok(Explanation {
            frames: action.to_string(),
            restricted: restricted.to_string(),
            scheduled: scheduled.to_string(),
            logical,
            physical,
        })
    }

    /// The schedule of an action on stored datasets, and those datasets.
    pub async fn schedule(
        &self,
        action: &Action,
    ) -> Result<(ScheduledAction, Datasets), EngineError> {
        let sources = action.frames().into_iter();
        let sources: BTreeSet<_> = sources
            .filter_map(|frame| match frame.kind() {
                FrameKind::Read { source, .. } => Some(source.clone()),
                _ => None,
            })
            .collect();
        let datasets = Datasets::open(self, &sources).await?;
        let limits = Limits {
            partitions: self.context.state().config().target_partitions(),
            workers: match &self.cluster {
                Some(cluster) => cluster.executor.workers(),
                None => 1,
            },
            ..self.limits
        };
        let restricted = restrict(action).map_err(PlanError::from)?;
        let scheduled = schedule(&restricted, &datasets, limits).map_err(PlanError::from)?;
        Ok((scheduled, datasets))
    }

    /// Run the materialized frames, each after those it reads, and then the action. The result has
    /// the columns of the action's layout, in the order of its coordinates.
    pub async fn run(&self, lowered: &Lowered) -> DfResult<Vec<RecordBatch>> {
        let run = async |scratch: Option<Scratch>| {
            for (step, filled) in &lowered.materialized {
                let rows = self.partitions(step, scratch.as_ref()).await?;
                fill(filled, rows, scratch.as_ref())?;
            }
            let rows = self.partitions(&lowered.action, scratch.as_ref()).await?;
            Ok(rows.concat())
        };
        self.with_tiles(lowered, run).await
    }

    /// The physical plan of each materialized frame, and then the action's. The frames are run,
    /// since a plan reads those before it.
    pub async fn physical_plans(&self, lowered: &Lowered) -> DfResult<Vec<Arc<dyn ExecutionPlan>>> {
        let run = async |scratch: Option<Scratch>| {
            let mut plans = Vec::new();
            for (step, filled) in &lowered.materialized {
                let frame = || self.frame(step, scratch.as_ref());
                plans.push(frame().create_physical_plan().await?);
                let rows = frame().collect_partitioned().await?;
                fill(filled, rows, scratch.as_ref())?;
            }
            let action = self.frame(&lowered.action, scratch.as_ref());
            plans.push(action.create_physical_plan().await?);
            Ok(plans)
        };
        self.with_tiles(lowered, run).await
    }

    /// Do something with a new directory for the tiles of these plans, if they have any, and delete it.
    async fn with_tiles<T>(
        &self,
        lowered: &Lowered,
        run: impl AsyncFnOnce(Option<Scratch>) -> DfResult<T>,
    ) -> DfResult<T> {
        let mut filled = lowered.materialized.iter().map(|(_, filled)| filled);
        if !filled.any(|filled| matches!(filled, Filled::Tiles(_))) {
            return run(None).await;
        }
        let scratch = match &self.scratch {
            Some(scratch) => scratch.clone(),
            None => directory(&std::env::temp_dir().to_string_lossy())
                .map_err(|error| DataFusionError::External(Box::new(error)))?,
        };
        let name = uuid::Uuid::new_v4().to_string();
        let directory = scratch.prefix().clone().join(name);
        let scratch = Scratch::new(scratch.object_store(), directory);
        let store = self.context.runtime_env().object_store(&scratch.store)?;
        let result = run(Some(scratch.clone())).await;
        scratch.close().await;
        let cleaned = delete(&scratch.store, store.as_ref(), &scratch.directory).await;
        let result = result?;
        cleaned?;
        Ok(result)
    }

    async fn partitions(
        &self,
        step: &Step,
        scratch: Option<&Scratch>,
    ) -> DfResult<Vec<Vec<RecordBatch>>> {
        let frame = self.frame(step, scratch);
        let Some(cluster) = &self.cluster else {
            return frame.collect_partitioned().await;
        };
        let context = Arc::new(frame.task_ctx());
        execute(frame.create_physical_plan().await?, context, cluster).await
    }

    pub(crate) fn frame(&self, step: &Step, scratch: Option<&Scratch>) -> DataFrame {
        let mut state = self.context.state();
        let config = state.config_mut();
        let rows = ENTRIES_IN_A_BATCH / step.width.max(1);
        let rows = rows.clamp(1, config.batch_size());
        *config = config.clone().with_batch_size(rows);
        if let Some(scratch) = scratch {
            *config = config.clone().with_extension(Arc::new(scratch.clone()));
        }
        DataFrame::new(state, step.plan.clone())
    }
}

/// Give the readers of a frame what its plan gave.
fn fill(filled: &Filled, rows: Vec<Vec<RecordBatch>>, scratch: Option<&Scratch>) -> DfResult<()> {
    match (filled, scratch) {
        (Filled::Rows(table), _) => table.fill(rows),
        (Filled::Tiles(table), Some(scratch)) => table.fill(scratch.store.clone(), rows),
        (Filled::Tiles(_), None) => return internal_err!("tiles were stored nowhere"),
    }
    Ok(())
}

impl Stores for Engine {
    fn store(&self, url: &ListingTableUrl) -> DfResult<Arc<dyn ObjectStore>> {
        self.context.runtime_env().object_store(url)
    }
}
