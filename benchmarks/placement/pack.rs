//! Rows as lists, without a copy: consecutive rows that agree on the first columns are one row, and the
//! others are lists of their values. A list ends where a batch does, so a sample can have two rows.

use std::fmt;
use std::sync::Arc;

use arrow::array::{ArrayRef, AsArray, ListArray, RecordBatch, UInt32Array};
use arrow::buffer::OffsetBuffer;
use arrow::compute::take;
use arrow::datatypes::{DataType, Field, Int64Type, Schema, SchemaRef};
use datafusion::common::Result;
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::physical_expr::{EquivalenceProperties, Partitioning, PhysicalExpr};
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    DisplayAs, DisplayFormatType, ExecutionPlan, ExecutionPlanProperties, PlanProperties,
    ReplaceChildrenOptions,
};
use futures::StreamExt;

use super::plans::ENTRIES_IN_A_BATCH;

/// The columns that stay a value on each row.
const KEY: [&str; 2] = ["strip", "col"];

#[derive(Debug)]
pub struct PackExec {
    input: Arc<dyn ExecutionPlan>,
    schema: SchemaRef,
    properties: Arc<PlanProperties>,
}

pub fn packed(schema: &Schema) -> SchemaRef {
    let fields = schema.fields().iter().map(|field| {
        if KEY.contains(&field.name().as_str()) {
            return field.as_ref().clone();
        }
        let element = Field::new_list_field(field.data_type().clone(), field.is_nullable());
        Field::new(field.name(), DataType::List(element.into()), false)
    });
    Arc::new(Schema::new(fields.collect::<Vec<_>>()))
}

impl PackExec {
    pub fn new(input: Arc<dyn ExecutionPlan>) -> PackExec {
        let schema = packed(&input.schema());
        let properties = PlanProperties::new(
            EquivalenceProperties::new(Arc::clone(&schema)),
            Partitioning::UnknownPartitioning(input.output_partitioning().partition_count()),
            input.pipeline_behavior(),
            input.boundedness(),
        );
        PackExec {
            input,
            schema,
            properties: Arc::new(properties),
        }
    }
}

fn pack(batch: &RecordBatch, schema: &SchemaRef) -> Result<RecordBatch> {
    let keys = batch.schema();
    let keys = keys.fields().iter().zip(batch.columns());
    let keys = keys.filter(|(field, _)| KEY.contains(&field.name().as_str()));
    let keys: Vec<&[i64]> = keys
        .map(|(_, key)| &key.as_primitive::<Int64Type>().values()[..])
        .collect();
    let rows = batch.num_rows();
    let mut starts = Vec::new();
    if rows > 0 {
        starts.push(0);
    }
    let differs = |row: &usize| keys.iter().any(|key| key[*row] != key[*row - 1]);
    starts.extend((1..rows).filter(differs).map(|row| row as u32));
    let mut offsets: Vec<i32> = starts.iter().map(|start| *start as i32).collect();
    offsets.push(rows as i32);
    let offsets = OffsetBuffer::new(offsets.into());
    let starts = UInt32Array::from(starts);
    let columns = batch.columns().iter().zip(schema.fields());
    let columns = columns.map(|(column, field)| -> Result<ArrayRef> {
        Ok(match field.data_type() {
            DataType::List(element) => {
                let (element, values) = (Arc::clone(element), Arc::clone(column));
                Arc::new(ListArray::new(element, offsets.clone(), values, None))
            }
            _ => take(column, &starts, None)?,
        })
    });
    let columns = columns.collect::<Result<_>>()?;
    Ok(RecordBatch::try_new(Arc::clone(schema), columns)?)
}

impl DisplayAs for PackExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PackExec")
    }
}

impl ExecutionPlan for PackExec {
    fn name(&self) -> &'static str {
        "PackExec"
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![&self.input]
    }

    fn benefits_from_input_partitioning(&self) -> Vec<bool> {
        vec![false]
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
        Ok(Arc::new(PackExec::new(children.swap_remove(0))))
    }

    fn with_new_children(
        self: Arc<Self>,
        mut children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        Ok(Arc::new(PackExec::new(children.swap_remove(0))))
    }

    fn execute(
        &self,
        partition: usize,
        context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        let schema = Arc::clone(&self.schema);
        // A scan gives batches of the size that its context says, which counts lists above this.
        let config = context.session_config().clone();
        let context = TaskContext::new(
            context.task_id(),
            context.session_id(),
            config.with_batch_size(ENTRIES_IN_A_BATCH),
            context.scalar_functions().clone(),
            context.higher_order_functions().clone(),
            context.aggregate_functions().clone(),
            context.window_functions().clone(),
            context.runtime_env(),
        );
        let rows = self.input.execute(partition, Arc::new(context))?;
        let lists = rows.map(move |batch| pack(&batch?, &schema));
        let schema = Arc::clone(&self.schema);
        Ok(Box::pin(RecordBatchStreamAdapter::new(schema, lists)))
    }
}
