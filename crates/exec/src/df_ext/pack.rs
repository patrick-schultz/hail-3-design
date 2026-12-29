//! Stored rows as lists: an operator that gives the consecutive rows of a key as one row, without a copy.

use std::cmp::Ordering;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use arrow::array::{ArrayRef, ListArray, RecordBatch, UInt32Array, make_comparator};
use arrow::buffer::OffsetBuffer;
use arrow::compute::{concat_batches, partition, take};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::common::{Result, exec_datafusion_err, internal_datafusion_err, internal_err};
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::physical_expr::expressions::Column;
use datafusion::physical_expr::{
    EquivalenceProperties, OrderingRequirements, Partitioning, PhysicalExpr,
};
use datafusion::physical_plan::metrics::{BaselineMetrics, ExecutionPlanMetricsSet, MetricsSet};
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    ChildrenPropertiesMode, DisplayAs, DisplayFormatType, ExecutionPlan, ExecutionPlanProperties,
    PlanProperties, ReplaceChildrenOptions,
};
use futures::{TryStreamExt, stream};

use super::ranges::{KEY_ORDER, in_key_order};

/// The most entries that a batch should have, unless one row has more. A larger batch takes more memory, and
/// more time once it does not fit in the processor's cache.
pub const ENTRIES_IN_A_BATCH: usize = 128_000;

/// A row for each value of a key, which has a list of what each other column has there. The columns keep
/// their names and their places.
///
/// The input is in the order of the key, and has the rows of one value in one partition. So a list is a
/// stretch of rows, and shares their memory. Only the rows of a list that is in several batches are copied.
#[derive(Clone, Debug)]
pub struct PackExec {
    input: Arc<dyn ExecutionPlan>,
    key: Vec<usize>,
    /// The rows of a batch that it asks its input for. The size that a session has is for the rows above,
    /// each of which has many of these.
    batch_size: usize,
    order: OrderingRequirements,
    properties: Arc<PlanProperties>,
    metrics: ExecutionPlanMetricsSet,
}

impl PackExec {
    pub fn try_new(
        input: Arc<dyn ExecutionPlan>,
        key: Vec<usize>,
        batch_size: usize,
    ) -> Result<PackExec> {
        let fields = input.schema();
        let of_key = key.iter().map(|&i| -> Arc<dyn PhysicalExpr> {
            Arc::new(Column::new(fields.field(i).name(), i))
        });
        let of_key: Vec<_> = of_key.collect();
        let order = in_key_order(of_key.clone());
        let order = order.ok_or_else(|| internal_datafusion_err!("lists of the rows of no key"))?;
        let fields = fields.fields().iter().enumerate().map(|(i, field)| {
            if key.contains(&i) {
                return field.as_ref().clone();
            }
            let element = Field::new_list_field(field.data_type().clone(), true);
            let list = DataType::List(Arc::new(element));
            Field::new(field.name(), list, field.is_nullable())
        });
        let schema = Arc::new(Schema::new(fields.collect::<Vec<_>>()));
        let partitioning = match input.output_partitioning() {
            Partitioning::Range(ranges)
                if ranges.ordering().iter().all(|by| of_key.contains(&by.expr)) =>
            {
                Partitioning::Range(ranges.clone())
            }
            other => Partitioning::UnknownPartitioning(other.partition_count()),
        };
        let properties = PlanProperties::new(
            EquivalenceProperties::new_with_orderings(schema, [order.clone()]),
            partitioning,
            input.pipeline_behavior(),
            input.boundedness(),
        );
        Ok(PackExec {
            input,
            key,
            batch_size,
            order: OrderingRequirements::from(order),
            properties: Arc::new(properties),
            metrics: ExecutionPlanMetricsSet::new(),
        })
    }

    pub(super) fn key(&self) -> &[usize] {
        &self.key
    }

    pub fn batch_size(&self) -> usize {
        self.batch_size
    }
}

impl DisplayAs for PackExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let schema = self.input.schema();
        let key = self.key.iter().map(|&i| schema.field(i).name().as_str());
        write!(f, "PackExec: {}", key.collect::<Vec<_>>().join(", "))
    }
}

impl ExecutionPlan for PackExec {
    fn name(&self) -> &'static str {
        "PackExec"
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

    fn required_input_ordering(&self) -> Vec<Option<OrderingRequirements>> {
        vec![Some(self.order.clone())]
    }

    fn maintains_input_order(&self) -> Vec<bool> {
        vec![true]
    }

    /// Rows of one key that are in two partitions would be two lists.
    fn benefits_from_input_partitioning(&self) -> Vec<bool> {
        vec![false]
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
        let input = children.swap_remove(0);
        let pack = PackExec::try_new(input, self.key.clone(), self.batch_size)?;
        Ok(Arc::new(pack))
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
        let config = context.session_config().clone();
        let context = TaskContext::new(
            context.task_id(),
            context.session_id(),
            config.with_batch_size(self.batch_size),
            context.scalar_functions().clone(),
            context.higher_order_functions().clone(),
            context.aggregate_functions().clone(),
            context.window_functions().clone(),
            context.runtime_env(),
        );
        let packing = Packing {
            rows: self.input.execute(partition, Arc::new(context))?,
            key: self.key.clone(),
            schema: self.schema(),
            last: vec![],
            ready: None,
        };
        let metrics = BaselineMetrics::new(&self.metrics, partition);
        let batches = stream::try_unfold(packing, |mut packing| async {
            let batch = packing.next().await?;
            Ok(batch.map(|batch| (batch, packing)))
        });
        let batches = batches.inspect_ok(move |batch| metrics.record_output(batch.num_rows()));
        let stream = RecordBatchStreamAdapter::new(self.schema(), batches);
        Ok(Box::pin(stream))
    }

    fn metrics(&self) -> Option<MetricsSet> {
        Some(self.metrics.clone_inner())
    }
}

/// One partition of it.
struct Packing {
    rows: SendableRecordBatchStream,
    key: Vec<usize>,
    schema: SchemaRef,
    /// The rows of the last list so far. The next batch can have more of them.
    last: Vec<RecordBatch>,
    /// Rows whose lists are whole, which come after a list that was given out.
    ready: Option<(RecordBatch, Vec<Range<usize>>)>,
}

impl Packing {
    async fn next(&mut self) -> Result<Option<RecordBatch>> {
        if let Some((rows, lists)) = self.ready.take() {
            return self.lists(&rows, &lists).map(Some);
        }
        while let Some(rows) = self.rows.try_next().await? {
            if rows.num_rows() == 0 {
                continue;
            }
            let key: Vec<ArrayRef> = self.key.iter().map(|&i| rows.column(i).clone()).collect();
            let mut lists = partition(&key)?.ranges();
            if self.goes_on(&rows)? {
                let more = lists.remove(0);
                self.last.push(rows.slice(more.start, more.len()));
            }
            let Some(last) = lists.pop() else {
                continue;
            };
            let whole = self.last_list()?;
            self.last.push(rows.slice(last.start, last.len()));
            match whole {
                Some(whole) => {
                    self.ready = Some((rows, lists)).filter(|(_, lists)| !lists.is_empty());
                    return Ok(Some(whole));
                }
                None if lists.is_empty() => {}
                None => return self.lists(&rows, &lists).map(Some),
            }
        }
        self.last_list()
    }

    /// Whether the first row is in the last list so far.
    fn goes_on(&self, rows: &RecordBatch) -> Result<bool> {
        let Some(last) = self.last.last() else {
            return Ok(false);
        };
        for &i in &self.key {
            let compare = make_comparator(last.column(i), rows.column(i), KEY_ORDER)?;
            if compare(0, 0) != Ordering::Equal {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The last list so far, as a row.
    fn last_list(&mut self) -> Result<Option<RecordBatch>> {
        let parts = std::mem::take(&mut self.last);
        let rows = match &parts[..] {
            [] => return Ok(None),
            [only] => only.clone(),
            [first, ..] => concat_batches(first.schema_ref(), &parts)?,
        };
        let every = 0..rows.num_rows();
        self.lists(&rows, &[every]).map(Some)
    }

    /// A row for each of these stretches, one after another.
    fn lists(&self, rows: &RecordBatch, lists: &[Range<usize>]) -> Result<RecordBatch> {
        let (Some(first), Some(last)) = (lists.first(), lists.last()) else {
            return internal_err!("no lists were made");
        };
        let place = |place: usize| i32::try_from(place);
        let ends = [first.start]
            .into_iter()
            .chain(lists.iter().map(|list| list.end));
        let offsets = ends.map(place).collect::<Result<Vec<i32>, _>>();
        let too_long = |_| exec_datafusion_err!("a list of {} rows is too long", last.end);
        let offsets = OffsetBuffer::new(offsets.map_err(too_long)?.into());
        let starts = lists.iter().map(|list| list.start as u32);
        let starts = UInt32Array::from_iter_values(starts);
        let columns = rows.columns().iter().zip(self.schema.fields());
        let columns = columns
            .enumerate()
            .map(|(i, (column, field))| match field.data_type() {
                DataType::List(element) if !self.key.contains(&i) => {
                    let (element, values) = (Arc::clone(element), Arc::clone(column));
                    let lists = ListArray::try_new(element, offsets.clone(), values, None)?;
                    Ok(Arc::new(lists) as ArrayRef)
                }
                _ => Ok(take(column, &starts, None)?),
            });
        let columns = columns.collect::<Result<Vec<_>>>()?;
        Ok(RecordBatch::try_new(Arc::clone(&self.schema), columns)?)
    }
}
