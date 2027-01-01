//! The entries, in memory, and a scan of them whose partitions are boxes. Workers find them by number, since they are
//! in this process.

use std::fmt;
use std::ops::Range;
use std::sync::{Arc, OnceLock, RwLock};

use arrow::array::{ArrayRef, Int32Array, Int64Array, ListArray, RecordBatch};
use arrow::buffer::{NullBuffer, OffsetBuffer};
use arrow::datatypes::{DataType, Field as ArrowField, Schema, SchemaRef};
use async_trait::async_trait;
use datafusion::catalog::{Session, TableProvider};
use datafusion::common::Result;
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::logical_expr::{AggregateUDF, Expr, ScalarUDF, TableType};
use datafusion::physical_expr::expressions::Column;
use datafusion::physical_expr::{EquivalenceProperties, Partitioning, PhysicalExpr};
use datafusion::physical_plan::execution_plan::{Boundedness, EmissionType};
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    DisplayAs, DisplayFormatType, ExecutionPlan, PlanProperties, ReplaceChildrenOptions,
};
use datafusion_proto::physical_plan::{PhysicalExtensionCodec, PhysicalProtoConverterExtension};
use futures::stream;
use hail_exec::df_ext::Codec;
use serde::{Deserialize, Serialize};

/// The samples in a block.
pub const BLOCK: usize = 4096;
/// The entries in memory, about. The rows are a multiple of `STRIP`.
const CELLS: usize = 200_000_000;
const STRIP: usize = 256;

/// Rows and blocks of samples, for each task.
pub type Boxes = Vec<(Range<usize>, Range<usize>)>;

/// A field of an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Depth,
    Calls,
    /// The calls where a third of the rows have too few of them, and the depth of the entries that have a call.
    SomeCalls,
    SomeDepth,
}

/// The fields of a table, by name.
pub type Fields = &'static [(&'static str, Field)];

pub struct Entries {
    /// How many rows are in memory.
    stored: usize,
    fields: Fields,
    /// The lists of each block and then of each field, one for each row. In whole rows there is one block.
    blocks: Vec<Vec<ListArray>>,
}

/// `splitmix64`.
pub fn random(seed: u64) -> u64 {
    let mut z = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// It depends on the cell alone, so both layouts have the same data. One in 33 is missing, or where rows differ, one
/// in 50 or in 10.
fn cell(row: usize, col: usize, field: Field) -> (i32, bool) {
    let bits = random(((row as u64) << 32) | col as u64);
    let unit = |bits: u64| (bits & 0xFFFF) as f64 / 65536.0;
    let value = match field {
        // About 30, and hardly ever below 10.
        Field::Depth | Field::SomeDepth => {
            let parts = (0..6).map(|i| (bits >> (40 + 4 * i) & 7) as i32);
            6 + parts.sum::<i32>() * 8 / 7
        }
        // As Hail packs it.
        Field::Calls | Field::SomeCalls => {
            let frequency = unit(random(row as u64)).powi(4) * 0.5;
            let alternate = |shift: u32| i32::from(unit(bits >> shift) < frequency);
            (alternate(0) + alternate(16)) << 3 | 4
        }
    };
    let called = match field {
        Field::Depth | Field::Calls => 0.97,
        Field::SomeDepth | Field::SomeCalls if random(row as u64 | 1 << 61).is_multiple_of(3) => {
            0.90
        }
        Field::SomeDepth | Field::SomeCalls => 0.98,
    };
    (value, unit(bits >> 32) < called)
}

impl Entries {
    pub fn generate(samples: usize, width: usize, fields: Fields) -> Arc<Entries> {
        let stored = (CELLS / samples).next_multiple_of(STRIP);
        let blocks = samples.div_ceil(width);
        let list = |block: usize, field: Field| {
            let cols = block * width..samples.min((block + 1) * width);
            // Many threads for whole rows, which are one list array.
            let threads = if blocks == 1 { 16 } else { 1 };
            let part = |rows: Range<usize>| {
                let cells = rows.flat_map(|row| cols.clone().map(move |col| cell(row, col, field)));
                cells.unzip::<i32, bool, Vec<_>, Vec<_>>()
            };
            let parts = std::thread::scope(|scope| {
                let share = stored / threads;
                let parts: Vec<_> = (0..threads)
                    .map(|i| scope.spawn(move || part(i * share..(i + 1) * share)))
                    .collect();
                let parts = parts.into_iter().map(|part| part.join().unwrap());
                parts.collect::<Vec<_>>()
            });
            let (values, defined): (Vec<_>, Vec<_>) = parts.into_iter().unzip();
            let nulls = NullBuffer::from(defined.concat());
            let values = Int32Array::new(values.concat().into(), Some(nulls));
            let element = ArrowField::new_list_field(DataType::Int32, true);
            let offsets = OffsetBuffer::from_lengths(std::iter::repeat_n(cols.len(), stored));
            ListArray::new(element.into(), offsets, Arc::new(values), None)
        };
        let list = |block| {
            fields
                .iter()
                .map(|&(_, field)| list(block, field))
                .collect::<Vec<_>>()
        };
        let list = &list;
        let blocks: Vec<usize> = (0..blocks).collect();
        let lists = blocks.chunks(16).flat_map(|blocks| {
            std::thread::scope(|scope| {
                let lists: Vec<_> = blocks
                    .iter()
                    .map(|&block| scope.spawn(move || list(block)))
                    .collect();
                lists
                    .into_iter()
                    .map(|list| list.join().unwrap())
                    .collect::<Vec<_>>()
            })
        });
        let entries = Entries {
            stored,
            fields,
            blocks: lists.collect(),
        };
        Arc::new(entries)
    }

    /// Some rows of a block, which do not cross the end of what is stored.
    fn batch(&self, block: usize, rows: Range<usize>, schema: &SchemaRef) -> RecordBatch {
        let mut columns: Vec<ArrayRef> = vec![
            Arc::new(Int64Array::from(vec![block as i64; rows.len()])),
            Arc::new(Int64Array::from_iter_values(
                rows.clone().map(|row| row as i64),
            )),
        ];
        for lists in &self.blocks[block] {
            columns.push(Arc::new(lists.slice(rows.start % self.stored, rows.len())));
        }
        RecordBatch::try_new(Arc::clone(schema), columns).unwrap()
    }
}

/// What a scan says to a worker.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sent {
    /// Its place among all [`TABLES`].
    table: usize,
    boxes: Boxes,
    /// Rows in a batch.
    together: usize,
    /// Whether every block is in one task only.
    is_by_block: bool,
}

fn tables() -> &'static RwLock<Vec<Arc<Entries>>> {
    static TABLES: OnceLock<RwLock<Vec<Arc<Entries>>>> = OnceLock::new();
    TABLES.get_or_init(RwLock::default)
}

/// The entries as a table with `block`, `row` and their fields, cut into boxes.
#[derive(Clone, Debug)]
pub struct Scan {
    sent: Sent,
    properties: Arc<PlanProperties>,
}

impl Scan {
    pub fn new(entries: &Arc<Entries>, boxes: Boxes, together: usize) -> Scan {
        let mut blocks: Vec<_> = boxes.iter().map(|(_, blocks)| blocks.clone()).collect();
        blocks.dedup();
        let table = {
            let mut tables = tables().write().unwrap();
            tables.push(Arc::clone(entries));
            tables.len() - 1
        };
        Scan::of(Sent {
            table,
            is_by_block: blocks.len() == boxes.len(),
            boxes,
            together,
        })
    }

    fn of(sent: Sent) -> Scan {
        let list = DataType::new_list(DataType::Int32, true);
        let mut columns = vec![
            ArrowField::new("block", DataType::Int64, false),
            ArrowField::new("row", DataType::Int64, false),
        ];
        let fields = tables().read().unwrap()[sent.table].fields;
        columns.extend(
            fields
                .iter()
                .map(|(name, _)| ArrowField::new(*name, list.clone(), false)),
        );
        let schema = Arc::new(Schema::new(columns));
        let count = sent.boxes.len();
        let partitioning = if sent.is_by_block {
            let block: Arc<dyn PhysicalExpr> = Arc::new(Column::new("block", 0));
            Partitioning::Hash(vec![block], count)
        } else {
            Partitioning::UnknownPartitioning(count)
        };
        let properties = PlanProperties::new(
            EquivalenceProperties::new(schema),
            partitioning,
            EmissionType::Incremental,
            Boundedness::Bounded,
        );
        Scan {
            sent,
            properties: Arc::new(properties),
        }
    }
}

#[async_trait]
impl TableProvider for Scan {
    fn schema(&self) -> SchemaRef {
        Arc::clone(self.properties.eq_properties.schema())
    }

    fn table_type(&self) -> TableType {
        TableType::Base
    }

    async fn scan(
        &self,
        _: &dyn Session,
        projection: Option<&[usize]>,
        _: &[Expr],
        _: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let scan: Arc<dyn ExecutionPlan> = Arc::new(self.clone());
        let Some(columns) = projection else {
            return Ok(scan);
        };
        let schema = TableProvider::schema(self);
        let columns = columns.iter().map(|&i| {
            let name = schema.field(i).name();
            let column: Arc<dyn PhysicalExpr> = Arc::new(Column::new(name, i));
            (column, name.clone())
        });
        let columns: Vec<_> = columns.collect();
        let projection =
            datafusion::physical_plan::projection::ProjectionExec::try_new(columns, scan)?;
        Ok(Arc::new(projection))
    }
}

impl DisplayAs for Scan {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Entries: {} boxes", self.sent.boxes.len())
    }
}

impl ExecutionPlan for Scan {
    fn name(&self) -> &'static str {
        "Entries"
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![]
    }

    fn apply_expressions(
        &self,
        _: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }

    fn replace_children(
        self: Arc<Self>,
        _: Vec<Arc<dyn ExecutionPlan>>,
        _: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        Ok(self)
    }

    fn with_new_children(
        self: Arc<Self>,
        _: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        Ok(self)
    }

    fn execute(&self, partition: usize, _: Arc<TaskContext>) -> Result<SendableRecordBatchStream> {
        let entries = Arc::clone(&tables().read().unwrap()[self.sent.table]);
        let (rows, blocks) = self.sent.boxes[partition].clone();
        let (together, schema) = (self.sent.together, ExecutionPlan::schema(self));
        // A strip at a time, and the blocks of each.
        let mut parts = vec![];
        let next = |at: usize, by: usize| rows.end.min((at / by + 1) * by);
        let mut start = rows.start;
        while start < rows.end {
            let end = next(start, STRIP);
            for block in blocks.clone() {
                let mut at = start;
                while at < end {
                    let to = end.min(at + together);
                    parts.push((block, at..to));
                    at = to;
                }
            }
            start = end;
        }
        let of = Arc::clone(&schema);
        let batches = parts
            .into_iter()
            .map(move |(block, rows)| Ok(entries.batch(block, rows, &of)));
        let batches = stream::iter(batches);
        Ok(Box::pin(RecordBatchStreamAdapter::new(schema, batches)))
    }
}

/// The codec of the prototype, which also sends a [`Scan`].
#[derive(Debug)]
pub struct WithEntries;

const MARK: &[u8] = b"entries";

impl PhysicalExtensionCodec for WithEntries {
    fn try_decode(
        &self,
        from: &[u8],
        inputs: &[Arc<dyn ExecutionPlan>],
        ctx: &TaskContext,
        converter: &dyn PhysicalProtoConverterExtension,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        match from.strip_prefix(MARK) {
            Some(sent) => Ok(Arc::new(Scan::of(serde_json::from_slice(sent).unwrap()))),
            None => Codec.try_decode(from, inputs, ctx, converter),
        }
    }

    fn try_encode(
        &self,
        node: Arc<dyn ExecutionPlan>,
        to: &mut Vec<u8>,
        converter: &dyn PhysicalProtoConverterExtension,
    ) -> Result<()> {
        let any: &dyn ExecutionPlan = node.as_ref();
        if let Some(scan) = any.downcast_ref::<Scan>() {
            to.extend_from_slice(MARK);
            serde_json::to_writer(to, &scan.sent).unwrap();
            return Ok(());
        }
        Codec.try_encode(node, to, converter)
    }

    fn try_encode_udf(&self, function: &ScalarUDF, to: &mut Vec<u8>) -> Result<()> {
        Codec.try_encode_udf(function, to)
    }

    fn try_decode_udf(&self, name: &str, from: &[u8]) -> Result<Arc<ScalarUDF>> {
        Codec.try_decode_udf(name, from)
    }

    fn try_encode_udaf(&self, function: &AggregateUDF, to: &mut Vec<u8>) -> Result<()> {
        Codec.try_encode_udaf(function, to)
    }

    fn try_decode_udaf(&self, name: &str, from: &[u8]) -> Result<Arc<AggregateUDF>> {
        Codec.try_decode_udaf(name, from)
    }
}
