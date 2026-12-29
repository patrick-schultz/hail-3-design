//! Storing the entries of a relation as tiles, and reading them back: a plan node and its operator, and a
//! table that is filled with where the tiles are.
//!
//! A tile is one row, whose values are lists of lists, as a stream of the Arrow IPC format. A partition
//! writes its tiles to a file of its own, one after another. So a tile is read with one request, and its
//! numbers are those of the file, without a copy.
//!
//! Not built yet: reading ahead by the size of the tiles, and reading only some fields.

use std::cmp::Ordering;
use std::fmt;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use arrow::array::{
    Array, ArrayData, ArrayRef, AsArray, Int64Array, ListArray, MutableArrayData, RecordBatch,
    StringArray, UInt64Array, make_array,
};
use arrow::buffer::{Buffer, OffsetBuffer};
use arrow::datatypes::{DataType, Field, Int64Type, Schema, SchemaRef, UInt64Type};
use arrow::ipc::reader::StreamDecoder;
use arrow::ipc::writer::StreamWriter;
use async_trait::async_trait;
use datafusion::catalog::{Session, TableProvider};
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::common::{
    DFSchema, DFSchemaRef, Result, exec_datafusion_err, exec_err, internal_err,
};
use datafusion::datasource::object_store::ObjectStoreUrl;
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::logical_expr::{
    Expr, Extension, LogicalPlan, TableType, UserDefinedLogicalNodeCore,
};
use datafusion::object_store::buffered::BufWriter;
use datafusion::object_store::path::Path;
use datafusion::object_store::{ObjectStore, ObjectStoreExt};
use datafusion::physical_expr::expressions::Column;
use datafusion::physical_expr::{EquivalenceProperties, Partitioning, PhysicalExpr};
use datafusion::physical_plan::execution_plan::{Boundedness, EmissionType};
use datafusion::physical_plan::projection::{ProjectionExec, ProjectionExpr};
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    ChildrenPropertiesMode, DisplayAs, DisplayFormatType, ExecutionPlan, ExecutionPlanProperties,
    PlanProperties, ReplaceChildrenOptions,
};
use futures::{StreamExt, TryStreamExt, stream};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, Semaphore};

use super::failed;
use super::ranges::in_key_order;

/// Where a run may leave files until it ends. A session has it as an extension.
#[derive(Clone, Debug)]
pub struct Scratch {
    pub store: ObjectStoreUrl,
    pub directory: Path,
    /// Each write has a permit until it ends.
    writes: Arc<Semaphore>,
}

/// The permits of [`Scratch`], more than there are writes at a time.
const WRITES: u32 = 1 << 20;

impl Scratch {
    pub fn new(store: ObjectStoreUrl, directory: Path) -> Scratch {
        Scratch {
            store,
            directory,
            writes: Arc::new(Semaphore::new(WRITES as usize)),
        }
    }

    /// Run something that writes to the directory, to its end even if this is dropped. A partition is
    /// dropped when another one fails, but a write to a local file goes on in a thread of its own, and
    /// would make the directory again after it was deleted.
    pub(crate) async fn write<T: Send + 'static>(
        &self,
        write: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        let permit = Arc::clone(&self.writes).acquire_owned().await;
        let permit = permit.map_err(failed)?;
        let write = tokio::spawn(async move {
            let _permit = permit;
            write.await
        });
        write.await.map_err(failed)?
    }

    /// Wait for the writes that have started, and refuse any other.
    pub(crate) async fn close(&self) {
        // It fails only if the scratch is closed already.
        let _permits = self.writes.acquire_many(WRITES).await;
        self.writes.close();
    }
}

/// Where a tile is, and which one it is. The first columns of a stored frame are its strip and its block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TileRef {
    pub strip: i64,
    pub block: i64,
    pub path: String,
    pub bytes: Range<u64>,
}

/// The columns that say where the tiles are, with the strips of each partition numbered from 0.
fn refs_schema() -> SchemaRef {
    let of = |(name, ty)| Field::new(name, ty, false);
    let columns = [
        ("strip", DataType::Int64),
        ("block", DataType::Int64),
        ("path", DataType::Utf8),
        ("start", DataType::UInt64),
        ("end", DataType::UInt64),
    ];
    Arc::new(Schema::new(columns.map(of).to_vec()))
}

fn to_batch(refs: &[TileRef]) -> Result<RecordBatch> {
    let strips = refs.iter().map(|tile| tile.strip);
    let blocks = refs.iter().map(|tile| tile.block);
    let paths = refs.iter().map(|tile| &tile.path);
    let starts = refs.iter().map(|tile| tile.bytes.start);
    let ends = refs.iter().map(|tile| tile.bytes.end);
    let columns: Vec<ArrayRef> = vec![
        Arc::new(Int64Array::from_iter_values(strips)),
        Arc::new(Int64Array::from_iter_values(blocks)),
        Arc::new(StringArray::from_iter_values(paths)),
        Arc::new(UInt64Array::from_iter_values(starts)),
        Arc::new(UInt64Array::from_iter_values(ends)),
    ];
    Ok(RecordBatch::try_new(refs_schema(), columns)?)
}

fn from_batch(batch: &RecordBatch) -> impl Iterator<Item = TileRef> {
    let [strips, blocks] = [0, 1].map(|i| batch.column(i).as_primitive::<Int64Type>());
    let paths = batch.column(2).as_string::<i32>();
    let [starts, ends] = [3, 4].map(|i| batch.column(i).as_primitive::<UInt64Type>());
    (0..batch.num_rows()).map(move |row| TileRef {
        strip: strips.value(row),
        block: blocks.value(row),
        path: paths.value(row).into(),
        bytes: starts.value(row)..ends.value(row),
    })
}

/// Stores columns of lists as tiles, and gives a row for each tile that says where it is.
///
/// Every list has the same length. A strip is the next rows of a partition, up to a number.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StoreTiles {
    input: LogicalPlan,
    rows: usize,
    cols: usize,
    schema: DFSchemaRef,
}

impl StoreTiles {
    pub fn try_new(input: LogicalPlan, rows: usize, cols: usize) -> Result<StoreTiles> {
        Ok(StoreTiles {
            input,
            rows,
            cols,
            schema: Arc::new(DFSchema::try_from(refs_schema())?),
        })
    }

    pub fn into_plan(self) -> LogicalPlan {
        LogicalPlan::Extension(Extension {
            node: Arc::new(self),
        })
    }

    pub(super) fn exec(
        &self,
        input: Arc<dyn ExecutionPlan>,
        scratch: Scratch,
    ) -> Result<StoreTilesExec> {
        StoreTilesExec::try_new(input, self.rows, self.cols, scratch)
    }
}

impl PartialOrd for StoreTiles {
    fn partial_cmp(&self, other: &StoreTiles) -> Option<Ordering> {
        (self.rows, self.cols, &self.input).partial_cmp(&(other.rows, other.cols, &other.input))
    }
}

impl UserDefinedLogicalNodeCore for StoreTiles {
    fn name(&self) -> &'static str {
        "StoreTiles"
    }

    fn inputs(&self) -> Vec<&LogicalPlan> {
        vec![&self.input]
    }

    fn schema(&self) -> &DFSchemaRef {
        &self.schema
    }

    fn expressions(&self) -> Vec<Expr> {
        vec![]
    }

    fn fmt_for_explain(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StoreTiles: {} by {}", self.rows, self.cols)
    }

    fn with_exprs_and_inputs(&self, _: Vec<Expr>, mut inputs: Vec<LogicalPlan>) -> Result<Self> {
        match (inputs.pop(), inputs.pop()) {
            (Some(input), None) => StoreTiles::try_new(input, self.rows, self.cols),
            _ => internal_err!("the entries of one input are stored"),
        }
    }

    /// Whatever is asked of the result, every column is stored.
    fn necessary_children_exprs(&self, _: &[usize]) -> Option<Vec<Vec<usize>>> {
        Some(vec![(0..self.input.schema().fields().len()).collect()])
    }
}

/// The operator of [`StoreTiles`].
#[derive(Clone, Debug)]
pub struct StoreTilesExec {
    input: Arc<dyn ExecutionPlan>,
    rows: usize,
    cols: usize,
    scratch: Scratch,
    /// The columns of a tile.
    tile: SchemaRef,
    properties: Arc<PlanProperties>,
}

impl StoreTilesExec {
    pub(super) fn try_new(
        input: Arc<dyn ExecutionPlan>,
        rows: usize,
        cols: usize,
        scratch: Scratch,
    ) -> Result<StoreTilesExec> {
        if rows == 0 || cols == 0 {
            return internal_err!("tiles of {rows} by {cols}");
        }
        let schema = input.schema();
        let columns = schema.fields().iter().map(|field| match field.data_type() {
            ty @ DataType::List(_) => {
                let rows = Field::new_list_field(ty.clone(), true);
                Ok(Field::new(field.name(), DataType::List(rows.into()), true))
            }
            ty => internal_err!("{} is a {ty}, and is stored as tiles", field.name()),
        });
        let properties = PlanProperties::new(
            EquivalenceProperties::new(refs_schema()),
            Partitioning::UnknownPartitioning(input.output_partitioning().partition_count()),
            EmissionType::Incremental,
            input.boundedness(),
        );
        Ok(StoreTilesExec {
            tile: Arc::new(Schema::new(columns.collect::<Result<Vec<_>>>()?)),
            input,
            rows,
            cols,
            scratch,
            properties: Arc::new(properties),
        })
    }

    pub(super) fn size(&self) -> [usize; 2] {
        [self.rows, self.cols]
    }

    pub(super) fn scratch(&self) -> &Scratch {
        &self.scratch
    }
}

impl DisplayAs for StoreTilesExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StoreTilesExec: {} by {}", self.rows, self.cols)
    }
}

impl ExecutionPlan for StoreTilesExec {
    fn name(&self) -> &'static str {
        "StoreTilesExec"
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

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
        let (Some(input), None) = (children.pop(), children.pop()) else {
            return internal_err!("the entries of one input are stored");
        };
        let scratch = self.scratch.clone();
        let stored = StoreTilesExec::try_new(input, self.rows, self.cols, scratch)?;
        Ok(Arc::new(stored))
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
        let store = context.runtime_env().object_store(&self.scratch.store)?;
        // Another attempt at the partition writes another file.
        let name = format!("{partition}-{}.tiles", uuid::Uuid::new_v4());
        let path = self.scratch.directory.clone().join(name);
        let writer = Writer {
            input: self.input.execute(partition, context)?,
            rest: None,
            size: [self.rows, self.cols],
            tile: Arc::clone(&self.tile),
            file: Arc::new(Mutex::new(BufWriter::new(store, path.clone()))),
            path: path.into(),
            scratch: self.scratch.clone(),
            strip: 0,
            written: 0,
        };
        let batches = stream::try_unfold(writer, |mut writer| async {
            let refs = writer.next().await?;
            Ok(refs.map(|refs| (refs, writer)))
        });
        let stream = RecordBatchStreamAdapter::new(refs_schema(), batches);
        Ok(Box::pin(stream))
    }
}

/// One partition of [`StoreTilesExec`]. It holds the rows of one strip, and one tile of it.
struct Writer {
    input: SendableRecordBatchStream,
    /// The rows of a batch that the last strip had no room for.
    rest: Option<RecordBatch>,
    size: [usize; 2],
    tile: SchemaRef,
    /// Shared with the write that is running.
    file: Arc<Mutex<BufWriter>>,
    path: String,
    scratch: Scratch,
    strip: i64,
    /// The size of the file so far.
    written: u64,
}

impl Writer {
    /// Store the next strip.
    async fn next(&mut self) -> Result<Option<RecordBatch>> {
        let strip = self.rows().await?;
        if strip.is_empty() {
            if self.written > 0 {
                let file = Arc::clone(&self.file);
                let end = async move { Ok(file.lock().await.shutdown().await?) };
                self.scratch.write(end).await?;
            }
            return Ok(None);
        }
        let lists = lists(&strip)?;
        let length = lists[0][0].value_length(0) as usize;
        let mut refs = Vec::new();
        for (block, from) in (0..).zip((0..length).step_by(self.size[1])) {
            let to = length.min(from + self.size[1]);
            let columns = lists.iter().map(|lists| tile(lists, from..to));
            let columns = columns.collect::<Result<_>>()?;
            let tile = RecordBatch::try_new(Arc::clone(&self.tile), columns)?;
            let mut stream = StreamWriter::try_new(Vec::new(), &self.tile)?;
            stream.write(&tile)?;
            let stream = stream.into_inner()?;
            let start = self.written;
            self.written += stream.len() as u64;
            let file = Arc::clone(&self.file);
            let put = async move { Ok(file.lock().await.put(stream.into()).await?) };
            self.scratch.write(put).await?;
            refs.push(TileRef {
                strip: self.strip,
                block,
                path: self.path.clone(),
                bytes: start..self.written,
            });
        }
        self.strip += 1;
        Ok(Some(to_batch(&refs)?))
    }

    /// The rows of the next strip, which are fewer only at the end.
    async fn rows(&mut self) -> Result<Vec<RecordBatch>> {
        let mut rows = Vec::new();
        let mut missing = self.size[0];
        while missing > 0 {
            let batch = match self.rest.take() {
                Some(rest) => rest,
                None => match self.input.try_next().await? {
                    Some(batch) => batch,
                    None => break,
                },
            };
            let taken = missing.min(batch.num_rows());
            if taken < batch.num_rows() {
                self.rest = Some(batch.slice(taken, batch.num_rows() - taken));
            }
            if taken > 0 {
                rows.push(batch.slice(0, taken));
            }
            missing -= taken;
        }
        Ok(rows)
    }
}

/// Each column of some batches, whose lists all have one length.
fn lists(batches: &[RecordBatch]) -> Result<Vec<Vec<&ListArray>>> {
    let columns = 0..batches[0].num_columns();
    let columns = columns.map(|column| {
        let lists = batches.iter().map(|batch| batch.column(column).as_list());
        lists.collect::<Vec<&ListArray>>()
    });
    let columns: Vec<_> = columns.collect();
    let length = columns.first().map_or(0, |lists| lists[0].value_length(0));
    for lists in columns.iter().flatten() {
        let mut lengths = lists.offsets().lengths();
        if lists.null_count() > 0 || !lengths.all(|other| other == length as usize) {
            return exec_err!("a row does not have {length} entries, as the others have");
        }
    }
    Ok(columns)
}

/// One tile of a strip, as one list of a list for each row.
fn tile(lists: &[&ListArray], places: Range<usize>) -> Result<ArrayRef> {
    let values: Vec<ArrayData> = lists.iter().map(|list| list.values().to_data()).collect();
    let rows: usize = lists.iter().map(|list| list.len()).sum();
    let size = rows * places.len();
    let mut cells = MutableArrayData::new(values.iter().collect(), false, size);
    for (i, list) in lists.iter().enumerate() {
        for &start in &list.offsets()[..list.len()] {
            let start = start as usize;
            cells.try_extend(i, start + places.start, start + places.end)?;
        }
    }
    let row = Field::new_list_field(lists[0].value_type(), true);
    let offsets = OffsetBuffer::from_repeated_length(places.len(), rows);
    let of_rows = ListArray::try_new(row.into(), offsets, make_array(cells.freeze()), None)?;
    let strip = Field::new_list_field(of_rows.data_type().clone(), true);
    let offsets = OffsetBuffer::from_lengths([rows]);
    let tile = ListArray::try_new(strip.into(), offsets, Arc::new(of_rows), None)?;
    Ok(Arc::new(tile))
}

/// A frame that was stored as tiles. The plans that read it are built before it is filled.
#[derive(Debug)]
pub struct StoredTiles {
    schema: SchemaRef,
    /// Where the tiles of each partition are.
    stored: OnceLock<(ObjectStoreUrl, Vec<Vec<RecordBatch>>)>,
}

impl StoredTiles {
    /// The first two columns are the number of the strip and that of the block.
    pub fn new(schema: SchemaRef) -> StoredTiles {
        StoredTiles {
            schema,
            stored: OnceLock::new(),
        }
    }

    /// Tell it what [`StoreTiles`] gave, which only the first call does.
    pub fn fill(&self, store: ObjectStoreUrl, partitions: Vec<Vec<RecordBatch>>) {
        let _ = self.stored.set((store, partitions));
    }

    /// Where the tiles are, and those of each strip. The strips are numbered through all partitions.
    pub(super) fn strips(&self) -> Result<(&ObjectStoreUrl, Vec<Vec<TileRef>>)> {
        let Some((store, stored)) = self.stored.get() else {
            return exec_err!("a stored frame is read before it was written");
        };
        let mut strips: Vec<Vec<TileRef>> = Vec::new();
        for partition in stored {
            // The strips of every partition before it.
            let before = strips.len() as i64;
            for tile in partition.iter().flat_map(from_batch) {
                let strip = before + tile.strip;
                if strips.len() as i64 == strip {
                    strips.push(vec![]);
                }
                let tiles = strips.last_mut();
                let tiles = tiles.ok_or_else(|| exec_datafusion_err!("a strip is missing"))?;
                tiles.push(TileRef { strip, ..tile });
            }
        }
        Ok((store, strips))
    }
}

#[async_trait]
impl TableProvider for StoredTiles {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }

    fn table_type(&self) -> TableType {
        TableType::Temporary
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&[usize]>,
        _: &[Expr],
        _: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let (store, strips) = self.strips()?;
        let count = state.config().target_partitions().min(strips.len()).max(1);
        let mut partitions = vec![vec![]; count];
        let total = strips.len();
        for (i, tiles) in strips.into_iter().enumerate() {
            partitions[i * count / total].extend(tiles);
        }
        let scan = ReadTilesExec::try_new(self.schema(), store.clone(), partitions)?;
        projected(Arc::new(scan), projection)
    }
}

/// A scan with only these of its columns.
pub(super) fn projected(
    scan: Arc<dyn ExecutionPlan>,
    projection: Option<&[usize]>,
) -> Result<Arc<dyn ExecutionPlan>> {
    let Some(projection) = projection else {
        return Ok(scan);
    };
    let schema = scan.schema();
    let columns = projection.iter().map(|&column| {
        let name = schema.field(column).name();
        ProjectionExpr::new(Arc::new(Column::new(name, column)), name)
    });
    Ok(Arc::new(ProjectionExec::try_new(columns, scan)?))
}

/// Reads tiles, in batches of one. The next one is read while the last is used.
#[derive(Clone, Debug)]
pub struct ReadTilesExec {
    schema: SchemaRef,
    store: ObjectStoreUrl,
    partitions: Vec<Vec<TileRef>>,
    properties: Arc<PlanProperties>,
}

impl ReadTilesExec {
    pub(super) fn try_new(
        schema: SchemaRef,
        store: ObjectStoreUrl,
        partitions: Vec<Vec<TileRef>>,
    ) -> Result<ReadTilesExec> {
        if schema.fields().len() < 2 {
            return internal_err!("a tile has a strip and a block");
        }
        let place = |i: usize| -> Arc<dyn PhysicalExpr> {
            Arc::new(Column::new(schema.field(i).name(), i))
        };
        let order = in_key_order([place(0), place(1)]);
        let properties = PlanProperties::new(
            EquivalenceProperties::new_with_orderings(Arc::clone(&schema), order),
            Partitioning::UnknownPartitioning(partitions.len()),
            EmissionType::Incremental,
            Boundedness::Bounded,
        );
        Ok(ReadTilesExec {
            schema,
            store,
            partitions,
            properties: Arc::new(properties),
        })
    }

    pub(super) fn store(&self) -> &ObjectStoreUrl {
        &self.store
    }

    pub(super) fn partitions(&self) -> &[Vec<TileRef>] {
        &self.partitions
    }
}

impl DisplayAs for ReadTilesExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tiles: usize = self.partitions.iter().map(Vec::len).sum();
        write!(f, "ReadTilesExec: {tiles} tiles")
    }
}

impl ExecutionPlan for ReadTilesExec {
    fn name(&self) -> &'static str {
        "ReadTilesExec"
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
        children: Vec<Arc<dyn ExecutionPlan>>,
        _: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        if children.is_empty() {
            Ok(self)
        } else {
            internal_err!("stored tiles have no input")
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
        let Some(tiles) = self.partitions.get(partition) else {
            return internal_err!("partition {partition} of {}", self.partitions.len());
        };
        let store = context.runtime_env().object_store(&self.store)?;
        let schema = Arc::clone(&self.schema);
        let tiles = stream::iter(tiles.clone()).map(move |tile| {
            let (store, schema) = (Arc::clone(&store), Arc::clone(&schema));
            async move { read(store.as_ref(), &schema, &tile).await }
        });
        let stream = RecordBatchStreamAdapter::new(self.schema(), tiles.buffered(2));
        Ok(Box::pin(stream))
    }
}

async fn read(store: &dyn ObjectStore, schema: &SchemaRef, tile: &TileRef) -> Result<RecordBatch> {
    let values = load(store, tile).await?;
    let places = [tile.strip, tile.block];
    let places = places.map(|place| -> ArrayRef { Arc::new(Int64Array::from(vec![place])) });
    let columns = places.into_iter().chain(values.columns().iter().cloned());
    Ok(RecordBatch::try_new(Arc::clone(schema), columns.collect())?)
}

/// The fields of a tile, on one row.
pub(super) async fn load(store: &dyn ObjectStore, tile: &TileRef) -> Result<RecordBatch> {
    let path = Path::parse(&tile.path).map_err(failed)?;
    let bytes = store.get_range(&path, tile.bytes.clone()).await?;
    let mut bytes = Buffer::from(bytes);
    let values = StreamDecoder::new().decode(&mut bytes)?;
    values.ok_or_else(|| exec_datafusion_err!("{path} does not hold a tile"))
}
