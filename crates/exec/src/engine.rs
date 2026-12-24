//! Planning an action, and running its plans.
//!
//! Not built yet: the report after a run, cancellation, and the model as
//! a second backend.

use std::fmt;
use std::sync::Arc;

use arrow::array::RecordBatch;
use datafusion::common::Result as DfResult;
use datafusion::dataframe::DataFrame;
use datafusion::execution::SessionStateBuilder;
use datafusion::logical_expr::LogicalPlan;
use datafusion::physical_optimizer::optimizer::PhysicalOptimizer;
use datafusion::physical_plan::ExecutionPlan;
use datafusion::prelude::{SessionConfig, SessionContext};
use hail_core::frames::{Action, FrameError};
use hail_core::restrict::restrict;
use hail_core::schedule::{Metadata, ScheduleError, schedule};

use crate::df_ext::NumberParametersLast;
use crate::lower::{LowerError, Lowered, Source, lower};

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error(transparent)]
    Restrict(#[from] FrameError),
    #[error(transparent)]
    Schedule(#[from] ScheduleError),
    #[error(transparent)]
    Lower(#[from] LowerError),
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

/// A session, which runs in this process.
pub struct Engine {
    context: SessionContext,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Engine({})", self.context.session_id())
    }
}

impl Engine {
    pub fn new(config: SessionConfig) -> Engine {
        let mut rules = PhysicalOptimizer::new().rules;
        rules.insert(0, Arc::new(NumberParametersLast));
        let state = SessionStateBuilder::new()
            .with_config(config)
            .with_default_features()
            .with_physical_optimizer_rules(rules)
            .build();
        Engine {
            context: SessionContext::new_with_state(state),
        }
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
        for (plan, table) in &lowered.materialized {
            plans.push(self.frame(plan).create_physical_plan().await?);
            table.fill(self.frame(plan).collect_partitioned().await?);
        }
        plans.push(self.frame(&lowered.action).create_physical_plan().await?);
        Ok(plans)
    }

    async fn materialize(&self, lowered: &Lowered) -> DfResult<()> {
        for (plan, table) in &lowered.materialized {
            table.fill(self.frame(plan).collect_partitioned().await?);
        }
        Ok(())
    }

    fn frame(&self, plan: &LogicalPlan) -> DataFrame {
        DataFrame::new(self.context.state(), plan.clone())
    }
}
