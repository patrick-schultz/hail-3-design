//! Several rows for each row of an input: a plan node and its operator.
//!
//! It is a union of projections of one input, which runs once. DataFusion has no plan for that: a union of
//! plans that are the same runs each of them.

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use arrow::array::RecordBatch;
use arrow::compute::filter_record_batch;
use arrow::datatypes::{Metadata, SchemaRef};
use datafusion::common::cast::as_boolean_array;
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::common::{DFSchema, DFSchemaRef, Result, internal_err, plan_err};
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::logical_expr::{
    Expr, ExprSchemable, Extension, LogicalPlan, UserDefinedLogicalNodeCore,
};
use datafusion::physical_expr::{EquivalenceProperties, Partitioning, PhysicalExpr};
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    ChildrenPropertiesMode, DisplayAs, DisplayFormatType, ExecutionPlan, ExecutionPlanProperties,
    PlanProperties, ReplaceChildrenOptions,
};
use futures::{StreamExt, TryStreamExt, stream};

/// What a branch gives for the rows where a condition is true.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd)]
pub struct Sends<E = Expr> {
    pub only: E,
    pub columns: Vec<E>,
}

impl<E> Sends<E> {
    fn exprs(&self) -> impl Iterator<Item = &E> {
        [&self.only].into_iter().chain(&self.columns)
    }
}

/// How to translate an expression over a schema.
type ToPhysical<'a> = dyn Fn(&Expr, &DFSchema) -> Result<Arc<dyn PhysicalExpr>> + 'a;

/// The rows that each branch gives, in no order. The branches have the same columns.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Expand {
    input: LogicalPlan,
    branches: Vec<Sends>,
    schema: DFSchemaRef,
}

impl Expand {
    pub fn try_new(input: LogicalPlan, branches: Vec<Sends>) -> Result<Expand> {
        let mut schema: Option<DFSchema> = None;
        for branch in &branches {
            let fields = branch.columns.iter();
            let fields = fields.map(|column| {
                let (_, field) = column.to_field(input.schema())?;
                Ok((None, field))
            });
            let fields = fields.collect::<Result<Vec<_>>>()?;
            let sent = DFSchema::new_with_metadata(fields, Metadata::default())?;
            let types = |schema: &DFSchema| -> Vec<_> {
                let fields = schema.fields().iter();
                let fields = fields.map(|field| (field.name().clone(), field.data_type().clone()));
                fields.collect()
            };
            match &schema {
                None => schema = Some(sent),
                Some(first) if types(first) == types(&sent) => {}
                Some(first) => return plan_err!("the branches give {first} and {sent}"),
            }
        }
        let Some(schema) = schema else {
            return plan_err!("rows are sent to no branch");
        };
        Ok(Expand {
            input,
            branches,
            schema: Arc::new(schema),
        })
    }

    pub fn into_plan(self) -> LogicalPlan {
        LogicalPlan::Extension(Extension {
            node: Arc::new(self),
        })
    }

    /// The operator, given how to translate an expression over the input.
    pub(super) fn exec(
        &self,
        input: Arc<dyn ExecutionPlan>,
        physical: &ToPhysical,
    ) -> Result<ExpandExec> {
        let physical = |expr: &Expr| physical(expr, self.input.schema());
        let branches = self.branches.iter().map(|branch| {
            Ok(Sends {
                only: physical(&branch.only)?,
                columns: branch.columns.iter().map(physical).collect::<Result<_>>()?,
            })
        });
        let schema = Arc::clone(self.schema.inner());
        Ok(ExpandExec::new(
            input,
            branches.collect::<Result<_>>()?,
            schema,
        ))
    }
}

impl PartialOrd for Expand {
    fn partial_cmp(&self, other: &Expand) -> Option<Ordering> {
        (&self.branches, &self.input).partial_cmp(&(&other.branches, &other.input))
    }
}

impl UserDefinedLogicalNodeCore for Expand {
    fn name(&self) -> &'static str {
        "Expand"
    }

    fn inputs(&self) -> Vec<&LogicalPlan> {
        vec![&self.input]
    }

    fn schema(&self) -> &DFSchemaRef {
        &self.schema
    }

    fn expressions(&self) -> Vec<Expr> {
        self.branches
            .iter()
            .flat_map(Sends::exprs)
            .cloned()
            .collect()
    }

    fn fmt_for_explain(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Expand: ")?;
        write_branches(f, &self.branches)
    }

    fn with_exprs_and_inputs(&self, exprs: Vec<Expr>, inputs: Vec<LogicalPlan>) -> Result<Self> {
        let Ok([input]) = <[LogicalPlan; 1]>::try_from(inputs) else {
            return internal_err!("the rows of one input are sent");
        };
        let mut exprs = exprs.into_iter();
        let branches = self.branches.iter().map(|branch| {
            let only = exprs.next()?;
            let columns: Vec<Expr> = exprs.by_ref().take(branch.columns.len()).collect();
            (columns.len() == branch.columns.len()).then_some(Sends { only, columns })
        });
        match branches.collect::<Option<Vec<_>>>() {
            Some(branches) => Expand::try_new(input, branches),
            None => internal_err!("a branch has lost its columns"),
        }
    }
}

fn write_branches<E: fmt::Display>(
    f: &mut fmt::Formatter<'_>,
    branches: &[Sends<E>],
) -> fmt::Result {
    for (i, branch) in branches.iter().enumerate() {
        let columns: Vec<String> = branch.columns.iter().map(ToString::to_string).collect();
        let between = if i == 0 { "" } else { "; " };
        write!(f, "{between}[{}] where {}", columns.join(", "), branch.only)?;
    }
    Ok(())
}

/// The operator of [`Expand`]. It gives a batch for each branch and each batch of the input. A branch that
/// every row goes to copies none of them.
#[derive(Clone, Debug)]
pub struct ExpandExec {
    input: Arc<dyn ExecutionPlan>,
    branches: Vec<Sends<Arc<dyn PhysicalExpr>>>,
    properties: Arc<PlanProperties>,
}

impl ExpandExec {
    pub(super) fn new(
        input: Arc<dyn ExecutionPlan>,
        branches: Vec<Sends<Arc<dyn PhysicalExpr>>>,
        schema: SchemaRef,
    ) -> ExpandExec {
        let partitions = input.output_partitioning().partition_count();
        let properties = PlanProperties::new(
            EquivalenceProperties::new(schema),
            Partitioning::UnknownPartitioning(partitions),
            input.pipeline_behavior(),
            input.boundedness(),
        );
        ExpandExec {
            input,
            branches,
            properties: Arc::new(properties),
        }
    }

    pub(super) fn branches(&self) -> &[Sends<Arc<dyn PhysicalExpr>>] {
        &self.branches
    }
}

/// What a branch gives for some rows, or `None` if it gives nothing.
fn sent(
    branch: &Sends<Arc<dyn PhysicalExpr>>,
    rows: &RecordBatch,
    schema: &SchemaRef,
) -> Result<Option<RecordBatch>> {
    let only = branch.only.evaluate(rows)?.into_array(rows.num_rows())?;
    let only = as_boolean_array(&only)?;
    let kept = match only.true_count() {
        0 => return Ok(None),
        count if count == rows.num_rows() => rows.clone(),
        _ => filter_record_batch(rows, only)?,
    };
    let columns = branch.columns.iter();
    let columns = columns.map(|column| column.evaluate(&kept)?.into_array(kept.num_rows()));
    let columns = columns.collect::<Result<Vec<_>>>()?;
    Ok(Some(RecordBatch::try_new(Arc::clone(schema), columns)?))
}

impl DisplayAs for ExpandExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExpandExec: ")?;
        write_branches(f, &self.branches)
    }
}

impl ExecutionPlan for ExpandExec {
    fn name(&self) -> &'static str {
        "ExpandExec"
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![&self.input]
    }

    /// It has a task for each partition of the input, and does little for each row.
    fn benefits_from_input_partitioning(&self) -> Vec<bool> {
        vec![false]
    }

    fn apply_expressions(
        &self,
        visit: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        for expr in self.branches.iter().flat_map(Sends::exprs) {
            if visit(expr)? == TreeNodeRecursion::Stop {
                return Ok(TreeNodeRecursion::Stop);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    }

    fn replace_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
        _: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let Ok([input]) = <[Arc<dyn ExecutionPlan>; 1]>::try_from(children) else {
            return internal_err!("the rows of one input are sent");
        };
        let expand = ExpandExec::new(input, self.branches.clone(), self.schema());
        Ok(Arc::new(expand))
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
        let rows = self.input.execute(partition, context)?;
        let (branches, schema) = (self.branches.clone(), self.schema());
        let batches = rows.map_ok(move |rows| {
            let (branches, schema) = (branches.clone(), Arc::clone(&schema));
            let batches = branches.into_iter();
            // One at a time, since what a branch gives can be as large as the rows.
            let batches = batches.map(move |branch| sent(&branch, &rows, &schema).transpose());
            stream::iter(batches).filter_map(async |batch| batch)
        });
        let stream = RecordBatchStreamAdapter::new(self.schema(), batches.try_flatten());
        Ok(Box::pin(stream))
    }
}
