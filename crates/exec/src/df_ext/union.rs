//! A union of inputs that are in the order of one key, which keeps that order: a plan node, its operator
//! and the planner that makes one of the other.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::sync::Arc;

use arrow::array::{DynComparator, RecordBatch, make_comparator};
use arrow::compute::BatchCoalescer;
use arrow::datatypes::{Field, Schema, SchemaRef};
use async_trait::async_trait;
use datafusion::catalog::Session;
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::common::{DFSchema, DFSchemaRef, Result, internal_datafusion_err, internal_err};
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
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    ChildrenPropertiesMode, DisplayAs, DisplayFormatType, ExecutionPlan, ExecutionPlanProperties,
    PlanProperties, ReplaceChildrenOptions,
};
use datafusion::physical_planner::{DefaultPhysicalPlanner, ExtensionPlanner, PhysicalPlanner};
use futures::{TryStreamExt, stream};

use super::expand::Expand;
use super::ranges::{KEY_ORDER, in_key_order};
use super::tasks::{InTasks, InTasksExec};
use super::tiles::{Scratch, StoreTiles};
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
        let size = context.session_config().batch_size();
        let inputs = inputs.collect::<Result<_>>()?;
        let merge = Merge::new(self.key.clone(), inputs, self.schema(), size);
        let metrics = BaselineMetrics::new(&self.metrics, partition);
        let batches = stream::try_unfold(merge, |mut merge| async {
            let batch = merge.next().await?;
            Ok(batch.map(|batch| (batch, merge)))
        });
        let batches = batches.inspect_ok(move |batch| metrics.record_output(batch.num_rows()));
        let stream = RecordBatchStreamAdapter::new(self.schema(), batches);
        Ok(Box::pin(stream))
    }

    fn metrics(&self) -> Option<MetricsSet> {
        Some(self.metrics.clone_inner())
    }
}

/// One partition of the union.
///
/// It takes a stretch of rows from one input, up to the first that comes after a row of another. Where a
/// key has many rows, as the number of a strip does, a stretch is most of a batch, and is passed on
/// without a copy. Short ones are put together.
struct Merge {
    key: Vec<usize>,
    inputs: Vec<SendableRecordBatchStream>,
    /// The rows of a batch of each input that were not taken yet. `None` if it has no more.
    heads: Vec<Option<RecordBatch>>,
    /// What puts short stretches together, and what is ready to be passed on.
    merged: BatchCoalescer,
    /// The number of rows from which a stretch is passed on as it is.
    long: usize,
}

impl Merge {
    fn new(
        key: Vec<usize>,
        inputs: Vec<SendableRecordBatchStream>,
        schema: SchemaRef,
        size: usize,
    ) -> Merge {
        let long = size.div_ceil(2);
        Merge {
            key,
            heads: vec![None; inputs.len()],
            inputs,
            merged: BatchCoalescer::new(schema, size)
                .with_biggest_coalesce_batch_size(Some(long - 1)),
            long,
        }
    }

    async fn next(&mut self) -> Result<Option<RecordBatch>> {
        loop {
            if let Some(batch) = self.merged.next_completed_batch() {
                return Ok(Some(batch));
            }
            let Some(stretch) = self.stretch().await? else {
                self.merged.finish_buffered_batch()?;
                return Ok(self.merged.next_completed_batch());
            };
            if stretch.num_rows() >= self.long {
                self.merged.finish_buffered_batch()?;
            }
            self.merged.push_batch(stretch)?;
        }
    }

    /// The next rows of the input whose next row is first.
    async fn stretch(&mut self) -> Result<Option<RecordBatch>> {
        for (head, input) in self.heads.iter_mut().zip(&mut self.inputs) {
            while head.as_ref().is_none_or(|head| head.num_rows() == 0) {
                match input.try_next().await? {
                    Some(batch) => *head = Some(batch),
                    None => {
                        *head = None;
                        break;
                    }
                }
            }
        }
        let heads = self.heads.iter().enumerate();
        let mut heads = heads.filter_map(|(i, head)| head.as_ref().map(|head| (i, head)));
        let Some((mut first, mut from)) = heads.next() else {
            return Ok(None);
        };
        // The inputs that are not first, each with its next row.
        let mut others = Vec::new();
        for (i, head) in heads {
            if self.compare(head, from)?(0).is_lt() {
                others.push((first, from));
                (first, from) = (i, head);
            } else {
                others.push((i, head));
            }
        }
        let mut length = from.num_rows();
        for (i, head) in others {
            let compare = self.compare(from, head)?;
            // Rows with one key are in the order of the inputs.
            let is_before = |row: usize| match compare(row) {
                Ordering::Equal => first < i,
                order => order.is_lt(),
            };
            if !is_before(length - 1) {
                length = partition_point(length - 1, is_before);
            }
        }
        let (stretch, rest) = (
            from.slice(0, length),
            from.slice(length, from.num_rows() - length),
        );
        self.heads[first] = Some(rest);
        Ok(Some(stretch))
    }

    /// Compares the key of a row of a batch with that of the first row of another.
    fn compare(
        &self,
        batch: &RecordBatch,
        other: &RecordBatch,
    ) -> Result<impl Fn(usize) -> Ordering> {
        let key = self.key.iter();
        let parts = key.map(|&i| make_comparator(batch.column(i), other.column(i), KEY_ORDER));
        let parts = parts.collect::<Result<Vec<DynComparator>, _>>()?;
        Ok(move |row| {
            let parts = parts.iter().map(|part| part(row, 0));
            parts.fold(Ordering::Equal, Ordering::then)
        })
    }
}

/// How many of the numbers `0..length` are in the part at their start where `is_before` holds.
fn partition_point(length: usize, is_before: impl Fn(usize) -> bool) -> usize {
    let (mut low, mut high) = (0, length);
    while low < high {
        let middle = usize::midpoint(low, high);
        if is_before(middle) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    low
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
        planner: &dyn PhysicalPlanner,
        node: &dyn UserDefinedLogicalNode,
        _: &[&LogicalPlan],
        inputs: &[Arc<dyn ExecutionPlan>],
        session: &dyn Session,
        context: &PhysicalPlanningContext,
    ) -> Result<Option<Arc<dyn ExecutionPlan>>> {
        if let Some(expand) = node.as_any().downcast_ref::<Expand>() {
            let [input] = inputs else {
                return internal_err!("the rows of one input are sent");
            };
            let physical = |expr: &Expr, schema: &DFSchema| {
                planner.create_physical_expr(expr, schema, session, context)
            };
            let expand = expand.exec(Arc::clone(input), &physical)?;
            return Ok(Some(Arc::new(expand)));
        }
        if let Some(tasks) = node.as_any().downcast_ref::<InTasks>() {
            let [input] = inputs else {
                return internal_err!("the rows of one input are brought together");
            };
            let tasks = InTasksExec::new(Arc::clone(input), tasks.count());
            return Ok(Some(Arc::new(tasks)));
        }
        if let Some(tiles) = node.as_any().downcast_ref::<StoreTiles>() {
            let ([input], Some(scratch)) = (inputs, session.config().get_extension::<Scratch>())
            else {
                return internal_err!("tiles are stored from one input, in a scratch directory");
            };
            let tiles = tiles.exec(Arc::clone(input), Scratch::clone(&scratch))?;
            return Ok(Some(Arc::new(tiles)));
        }
        let Some(union) = node.as_any().downcast_ref::<OrderedUnion>() else {
            return Ok(None);
        };
        let union = OrderedUnionExec::try_new(inputs.to_vec(), union.key_columns())?;
        Ok(Some(Arc::new(union)))
    }
}
