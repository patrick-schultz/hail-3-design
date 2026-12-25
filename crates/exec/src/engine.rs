//! Planning an action, and running its plans.
//!
//! Not built yet: the report after a run, a result that is not held in memory, and the model as a
//! second backend. A run is cancelled by dropping its future.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use arrow::array::RecordBatch;
use datafusion::common::{DataFusionError, Result as DfResult};
use datafusion::dataframe::DataFrame;
use datafusion::datasource::listing::ListingTableUrl;
use datafusion::execution::SessionStateBuilder;
use datafusion::object_store::ObjectStore;
use datafusion::physical_optimizer::optimizer::PhysicalOptimizer;
use datafusion::physical_plan::ExecutionPlan;
use datafusion::prelude::{SessionConfig, SessionContext};
use hail_core::frames::{Action, FrameError, FrameKind};
use hail_core::layout::Layout;
use hail_core::restrict::restrict;
use hail_core::schedule::{Metadata, ScheduleError, schedule};

use crate::df_ext::{BufferLastMerge, ColumnsFirst, NumberParametersLast};
use crate::lower::{LowerError, Lowered, Source, Step, lower};
use crate::storage::{Datasets, NewDataset, StorageError, StoredDataset, Stores, write};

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

/// The plans of an action, through every pass.
pub fn plan(
    action: &Action,
    metadata: &dyn Metadata,
    source: &dyn Source,
) -> Result<Lowered, PlanError> {
    let scheduled = schedule(&restrict(action)?, metadata)?;
    Ok(lower(&scheduled, source)?)
}

/// The most entries a batch of rows should have, unless one row has more. A larger batch takes more
/// memory, and more time once it does not fit in the processor's cache.
const ENTRIES_IN_A_BATCH: usize = 128_000;

/// A session, which runs in this process. Paths are of the local file system, unless a store is
/// added for others.
pub struct Engine {
    context: SessionContext,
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
        options.optimizer.prefer_hash_join = false;
        options.execution.enable_file_stream_work_stealing = false;
        let mut rules = PhysicalOptimizer::new().rules;
        rules.insert(0, Arc::new(NumberParametersLast));
        rules.insert(1, Arc::new(ColumnsFirst));
        rules.push(Arc::new(BufferLastMerge));
        let state = SessionStateBuilder::new()
            .with_config(config)
            .with_default_features()
            .with_physical_optimizer_rules(rules)
            .build();
        Engine {
            context: SessionContext::new_with_state(state),
        }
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
        let sources = action.frames().into_iter();
        let sources: BTreeSet<_> = sources
            .filter_map(|frame| match frame.kind() {
                FrameKind::Read { source, .. } => Some(source.clone()),
                _ => None,
            })
            .collect();
        let datasets = Datasets::open(self, &sources).await?;
        Ok(plan(action, &datasets, &datasets)?)
    }

    /// Run the materialized frames, each after those it reads, and then the action. The result has
    /// the columns of the action's layout, in the order of its coordinates.
    pub async fn run(&self, lowered: &Lowered) -> DfResult<Vec<RecordBatch>> {
        self.materialize(lowered).await?;
        self.frame(&lowered.action).collect().await
    }

    /// The physical plan of each materialized frame, and then the action's. The frames are run,
    /// since a plan reads those before it.
    pub async fn physical_plans(&self, lowered: &Lowered) -> DfResult<Vec<Arc<dyn ExecutionPlan>>> {
        let mut plans = Vec::new();
        for (step, table) in &lowered.materialized {
            plans.push(self.frame(step).create_physical_plan().await?);
            table.fill(self.frame(step).collect_partitioned().await?);
        }
        plans.push(self.frame(&lowered.action).create_physical_plan().await?);
        Ok(plans)
    }

    async fn materialize(&self, lowered: &Lowered) -> DfResult<()> {
        for (step, table) in &lowered.materialized {
            table.fill(self.frame(step).collect_partitioned().await?);
        }
        Ok(())
    }

    pub(crate) fn frame(&self, step: &Step) -> DataFrame {
        let mut state = self.context.state();
        let config = state.config_mut();
        let rows = ENTRIES_IN_A_BATCH / step.width.max(1);
        let rows = rows.clamp(1, config.batch_size());
        *config = config.clone().with_batch_size(rows);
        DataFrame::new(state, step.plan.clone())
    }
}

impl Stores for Engine {
    fn store(&self, url: &ListingTableUrl) -> DfResult<Arc<dyn ObjectStore>> {
        self.context.runtime_env().object_store(url)
    }
}
