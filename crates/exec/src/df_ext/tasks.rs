//! Bringing the rows of several partitions together before an aggregate: a plan node and its operator.

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::common::{DFSchemaRef, Result, internal_err};
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::logical_expr::{Expr, Extension, LogicalPlan, UserDefinedLogicalNodeCore};
use datafusion::physical_expr::{EquivalenceProperties, Partitioning, PhysicalExpr};
use datafusion::physical_plan::stream::RecordBatchReceiverStream;
use datafusion::physical_plan::{
    ChildrenPropertiesMode, DisplayAs, DisplayFormatType, ExecutionPlan, ExecutionPlanProperties,
    PlanProperties, ReplaceChildrenOptions,
};
use futures::StreamExt;

/// The same rows, in this many partitions or fewer. Each has the rows of some partitions of the input, in
/// any order.
///
/// It is not an exchange: the task of a partition runs the partitions of the input that it needs, each on
/// a thread of its own.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InTasks {
    input: LogicalPlan,
    count: usize,
}

impl InTasks {
    pub fn new(input: LogicalPlan, count: usize) -> InTasks {
        InTasks { input, count }
    }

    pub fn into_plan(self) -> LogicalPlan {
        LogicalPlan::Extension(Extension {
            node: Arc::new(self),
        })
    }

    pub(super) fn count(&self) -> usize {
        self.count
    }
}

impl PartialOrd for InTasks {
    fn partial_cmp(&self, other: &InTasks) -> Option<Ordering> {
        (self.count, &self.input).partial_cmp(&(other.count, &other.input))
    }
}

impl UserDefinedLogicalNodeCore for InTasks {
    fn name(&self) -> &'static str {
        "InTasks"
    }

    fn inputs(&self) -> Vec<&LogicalPlan> {
        vec![&self.input]
    }

    fn schema(&self) -> &DFSchemaRef {
        self.input.schema()
    }

    fn expressions(&self) -> Vec<Expr> {
        vec![]
    }

    fn fmt_for_explain(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InTasks: {}", self.count)
    }

    fn with_exprs_and_inputs(&self, _: Vec<Expr>, mut inputs: Vec<LogicalPlan>) -> Result<Self> {
        match (inputs.pop(), inputs.pop()) {
            (Some(input), None) => Ok(InTasks::new(input, self.count)),
            _ => internal_err!("the rows of one input are brought together"),
        }
    }

    /// The columns that are asked for.
    fn necessary_children_exprs(&self, columns: &[usize]) -> Option<Vec<Vec<usize>>> {
        Some(vec![columns.to_vec()])
    }
}

/// The operator of [`InTasks`].
#[derive(Clone, Debug)]
pub struct InTasksExec {
    input: Arc<dyn ExecutionPlan>,
    count: usize,
    properties: Arc<PlanProperties>,
}

impl InTasksExec {
    pub fn new(input: Arc<dyn ExecutionPlan>, count: usize) -> InTasksExec {
        let partitions = input.output_partitioning().partition_count();
        let properties = PlanProperties::new(
            EquivalenceProperties::new(input.schema()),
            Partitioning::UnknownPartitioning(partitions.min(count.max(1))),
            input.pipeline_behavior(),
            input.boundedness(),
        );
        InTasksExec {
            input,
            count,
            properties: Arc::new(properties),
        }
    }

    pub(super) fn count(&self) -> usize {
        self.count
    }
}

impl DisplayAs for InTasksExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InTasksExec: {}", self.count)
    }
}

impl ExecutionPlan for InTasksExec {
    fn name(&self) -> &'static str {
        "InTasksExec"
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![&self.input]
    }

    fn apply_expressions(
        &self,
        _: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }

    fn replace_children(
        self: Arc<Self>,
        mut children: Vec<Arc<dyn ExecutionPlan>>,
        _: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        match (children.pop(), children.pop()) {
            (Some(input), None) => Ok(Arc::new(InTasksExec::new(input, self.count))),
            _ => internal_err!("the rows of one input are brought together"),
        }
    }

    fn with_new_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.replace_children(
            children,
            ReplaceChildrenOptions::new(ChildrenPropertiesMode::Recompute),
        )
    }

    fn execute(
        &self,
        partition: usize,
        context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        let from = self.input.output_partitioning().partition_count();
        let to = self.properties.output_partitioning().partition_count();
        if partition >= to {
            return internal_err!("partition {partition} of {to}");
        }
        let of_input = partition * from / to..(partition + 1) * from / to;
        if of_input.len() == 1 {
            return self.input.execute(of_input.start, context);
        }
        // Each partition can have one batch ready while another is taken.
        let mut rows = RecordBatchReceiverStream::builder(self.schema(), of_input.len());
        for partition in of_input {
            let mut batches = self.input.execute(partition, Arc::clone(&context))?;
            let ready = rows.tx();
            rows.spawn(async move {
                while let Some(batch) = batches.next().await {
                    let failed = batch.is_err();
                    // Whoever reads them may have stopped.
                    if ready.send(batch).await.is_err() || failed {
                        break;
                    }
                }
                Ok(())
            });
        }
        Ok(rows.build())
    }
}
