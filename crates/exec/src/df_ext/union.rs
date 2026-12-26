//! A union of inputs that are in the order of one key, which keeps that order: a plan node, its operator
//! and the planner that makes one of the other.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::sync::Arc;

use arrow::datatypes::{Field, Schema, SchemaRef};
use async_trait::async_trait;
use datafusion::catalog::Session;
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::common::{DFSchema, DFSchemaRef, Result, internal_datafusion_err, internal_err};
use datafusion::execution::memory_pool::MemoryConsumer;
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::logical_expr::physical_planning_context::PhysicalPlanningContext;
use datafusion::logical_expr::{
    Expr, Extension, LogicalPlan, LogicalPlanBuilder, UserDefinedLogicalNode,
    UserDefinedLogicalNodeCore,
};
use datafusion::physical_expr::expressions::Column;
use datafusion::physical_expr::{
    EquivalenceProperties, LexOrdering, OrderingRequirements, Partitioning, PhysicalExpr,
};
use datafusion::physical_plan::execution_plan::{Boundedness, EmissionType};
use datafusion::physical_plan::metrics::{BaselineMetrics, ExecutionPlanMetricsSet, MetricsSet};
use datafusion::physical_plan::sorts::streaming_merge::StreamingMergeBuilder;
use datafusion::physical_plan::{
    ChildrenPropertiesMode, DisplayAs, DisplayFormatType, ExecutionPlan, ExecutionPlanProperties,
    PlanProperties, ReplaceChildrenOptions,
};
use datafusion::physical_planner::{DefaultPhysicalPlanner, ExtensionPlanner, PhysicalPlanner};

use super::ranges::in_key_order;
use crate::primitives::column;

/// Every row of every input, in the order of a key that each of them is in the order of. Rows with the
/// same key are in the order of the inputs.
///
/// The inputs have the same columns. Partition `i` is of partition `i` of each input, so if they are the
/// same ranges of a key, so are those of the result.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OrderedUnion {
    inputs: Vec<LogicalPlan>,
    key: Vec<String>,
    schema: DFSchemaRef,
}

impl OrderedUnion {
    pub fn try_new(inputs: Vec<LogicalPlan>, key: Vec<String>) -> Result<OrderedUnion> {
        let schemas = inputs.iter().map(|input| input.schema().inner());
        let schema = DFSchema::try_from(union_schema(schemas)?)?;
        for name in &key {
            schema
                .index_of_column_by_name(None, name)
                .ok_or_else(|| internal_datafusion_err!("an ordered union has no column {name}"))?;
        }
        Ok(OrderedUnion {
            inputs,
            key,
            schema: Arc::new(schema),
        })
    }

    pub fn into_plan(self) -> LogicalPlan {
        LogicalPlan::Extension(Extension {
            node: Arc::new(self),
        })
    }

    fn key_columns(&self) -> Vec<usize> {
        let key = self.key.iter();
        key.filter_map(|name| self.schema.index_of_column_by_name(None, name))
            .collect()
    }
}

/// The columns of every input, which can be NULL if they can be in one of them.
fn union_schema<'a>(schemas: impl Iterator<Item = &'a SchemaRef>) -> Result<Schema> {
    let mut fields: Vec<Field> = Vec::new();
    for (i, schema) in schemas.enumerate() {
        let of_input = schema.fields().iter();
        let of_input = of_input
            .map(|field| Field::new(field.name(), field.data_type().clone(), field.is_nullable()));
        let of_input: Vec<Field> = of_input.collect();
        if i == 0 {
            fields = of_input;
            continue;
        }
        let same =
            |(a, b): (&Field, &Field)| a.name() == b.name() && a.data_type() == b.data_type();
        if fields.len() != of_input.len() || !fields.iter().zip(&of_input).all(same) {
            return internal_err!(
                "the inputs of an ordered union have the columns {fields:?} and {of_input:?}"
            );
        }
        for (field, other) in fields.iter_mut().zip(of_input) {
            field.set_nullable(field.is_nullable() || other.is_nullable());
        }
    }
    Ok(Schema::new(fields))
}

impl PartialOrd for OrderedUnion {
    fn partial_cmp(&self, other: &OrderedUnion) -> Option<Ordering> {
        (&self.key, &self.inputs).partial_cmp(&(&other.key, &other.inputs))
    }
}

impl UserDefinedLogicalNodeCore for OrderedUnion {
    fn name(&self) -> &'static str {
        "OrderedUnion"
    }

    fn inputs(&self) -> Vec<&LogicalPlan> {
        self.inputs.iter().collect()
    }

    fn schema(&self) -> &DFSchemaRef {
        &self.schema
    }

    fn expressions(&self) -> Vec<Expr> {
        vec![]
    }

    /// A filter on any column can be applied to the inputs instead.
    fn prevent_predicate_push_down_columns(&self) -> HashSet<String> {
        HashSet::new()
    }

    fn fmt_for_explain(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OrderedUnion: {}", self.key.join(", "))
    }

    /// Each input is asked for the same columns, and can keep one more that a filter in it reads.
    fn with_exprs_and_inputs(&self, _: Vec<Expr>, inputs: Vec<LogicalPlan>) -> Result<Self> {
        let has =
            |input: &LogicalPlan, name: &str| input.schema().has_column_with_unqualified_name(name);
        let columns = self
            .schema
            .fields()
            .iter()
            .map(|field| field.name().clone());
        let columns = columns.filter(|name| inputs.iter().all(|input| has(input, name)));
        let columns: Vec<String> = columns.collect();
        let inputs = inputs.into_iter().map(|input| {
            if input.schema().fields().len() == columns.len() {
                return Ok(input);
            }
            let columns = columns.iter().map(|name| column(name));
            LogicalPlanBuilder::from(input).project(columns)?.build()
        });
        OrderedUnion::try_new(inputs.collect::<Result<_>>()?, self.key.clone())
    }

    /// The columns that are asked for, and the key.
    fn necessary_children_exprs(&self, columns: &[usize]) -> Option<Vec<Vec<usize>>> {
        let columns: BTreeSet<usize> = columns.iter().copied().chain(self.key_columns()).collect();
        let columns: Vec<usize> = columns.into_iter().collect();
        Some(vec![columns; self.inputs.len()])
    }
}

/// The operator of [`OrderedUnion`].
#[derive(Clone, Debug)]
pub struct OrderedUnionExec {
    inputs: Vec<Arc<dyn ExecutionPlan>>,
    key: Vec<usize>,
    order: LexOrdering,
    properties: Arc<PlanProperties>,
    metrics: ExecutionPlanMetricsSet,
}

impl OrderedUnionExec {
    pub fn try_new(
        inputs: Vec<Arc<dyn ExecutionPlan>>,
        key: Vec<usize>,
    ) -> Result<OrderedUnionExec> {
        let schemas: Vec<SchemaRef> = inputs.iter().map(|input| input.schema()).collect();
        let schema: SchemaRef = Arc::new(union_schema(schemas.iter())?);
        let columns = key.iter().map(|&i| -> Arc<dyn PhysicalExpr> {
            Arc::new(Column::new(schema.field(i).name(), i))
        });
        let order = in_key_order(columns);
        let order = order.ok_or_else(|| internal_datafusion_err!("an ordered union by no key"))?;
        let mut partitionings = inputs.iter().map(|input| input.output_partitioning());
        let Some(first) = partitionings.next() else {
            return internal_err!("an ordered union of nothing");
        };
        let count = first.partition_count();
        let mut is_same = true;
        for other in partitionings {
            if other.partition_count() != count {
                let other = other.partition_count();
                return internal_err!("an ordered union of {count} partitions and {other}");
            }
            is_same &= other == first;
        }
        let partitioning = match first {
            Partitioning::Range(_) | Partitioning::Hash(..) if is_same => first.clone(),
            _ => Partitioning::UnknownPartitioning(count),
        };
        let is_bounded =
            |input: &Arc<dyn ExecutionPlan>| input.boundedness() == Boundedness::Bounded;
        if !inputs.iter().all(is_bounded) {
            return internal_err!("an ordered union of an input with no end");
        }
        let properties = PlanProperties::new(
            EquivalenceProperties::new_with_orderings(schema, [order.clone()]),
            partitioning,
            EmissionType::Incremental,
            Boundedness::Bounded,
        );
        Ok(OrderedUnionExec {
            inputs,
            key,
            order,
            properties: Arc::new(properties),
            metrics: ExecutionPlanMetricsSet::new(),
        })
    }

    pub(super) fn key(&self) -> &[usize] {
        &self.key
    }
}

impl DisplayAs for OrderedUnionExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OrderedUnionExec: {}", self.order)
    }
}

impl ExecutionPlan for OrderedUnionExec {
    fn name(&self) -> &'static str {
        "OrderedUnionExec"
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

    fn required_input_ordering(&self) -> Vec<Option<OrderingRequirements>> {
        vec![Some(OrderingRequirements::from(self.order.clone())); self.inputs.len()]
    }

    fn maintains_input_order(&self) -> Vec<bool> {
        vec![true; self.inputs.len()]
    }

    /// Partitions of one input that were cut further would not match those of the others.
    fn benefits_from_input_partitioning(&self) -> Vec<bool> {
        vec![false; self.inputs.len()]
    }

    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        self.inputs.iter().collect()
    }

    fn apply_expressions(
        &self,
        _: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }

    fn replace_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
        _: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let union = OrderedUnionExec::try_new(children, self.key.clone())?;
        Ok(Arc::new(union))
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
        let inputs = self.inputs.iter();
        let inputs = inputs.map(|input| input.execute(partition, Arc::clone(&context)));
        let consumer = MemoryConsumer::new(format!("OrderedUnionExec[{partition}]"));
        StreamingMergeBuilder::new()
            .with_streams(inputs.collect::<Result<_>>()?)
            .with_schema(self.schema())
            .with_expressions(&self.order)
            .with_metrics(BaselineMetrics::new(&self.metrics, partition))
            .with_batch_size(context.session_config().batch_size())
            .with_reservation(consumer.register(&context.runtime_env().memory_pool))
            // It would take rows with one key from each input in turn.
            .with_round_robin_tie_breaker(false)
            .build()
    }

    fn metrics(&self) -> Option<MetricsSet> {
        Some(self.metrics.clone_inner())
    }
}

/// DataFusion's planner, and our nodes.
#[derive(Debug)]
pub struct Planner;

#[async_trait]
impl datafusion::execution::context::QueryPlanner for Planner {
    async fn create_physical_plan(
        &self,
        plan: &LogicalPlan,
        session: &dyn Session,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let planner = DefaultPhysicalPlanner::with_extension_planners(vec![Arc::new(OurNodes)]);
        planner.create_physical_plan(plan, session).await
    }
}

struct OurNodes;

#[async_trait]
impl ExtensionPlanner for OurNodes {
    async fn plan_extension(
        &self,
        _: &dyn PhysicalPlanner,
        node: &dyn UserDefinedLogicalNode,
        _: &[&LogicalPlan],
        inputs: &[Arc<dyn ExecutionPlan>],
        _: &dyn Session,
        _: &PhysicalPlanningContext,
    ) -> Result<Option<Arc<dyn ExecutionPlan>>> {
        let Some(union) = node.as_any().downcast_ref::<OrderedUnion>() else {
            return Ok(None);
        };
        let union = OrderedUnionExec::try_new(inputs.to_vec(), union.key_columns())?;
        Ok(Some(Arc::new(union)))
    }
}
