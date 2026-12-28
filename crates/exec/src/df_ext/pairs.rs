//! The products of stored tiles: a table with a row for each two tiles of a strip, and its operator, which
//! loads them.
//!
//! The rows are cut into boxes, and each box is a partition. A box has a range of blocks for the first tile,
//! a range for the second, and a range of strips. Whoever multiplies its tiles has every thread of the
//! process for it, so a process runs one box at a time.
//!
//! Not built yet: leaving out pairs that are not needed; a product of no rows, whose size nothing says.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use arrow::array::{ArrayRef, Int64Array, RecordBatch};
use arrow::datatypes::SchemaRef;
use async_trait::async_trait;
use datafusion::catalog::{Session, TableProvider};
use datafusion::common::runtime::SpawnedTask;
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::common::{Result, exec_err, internal_err};
use datafusion::datasource::object_store::ObjectStoreUrl;
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::logical_expr::{Expr, TableType};
use datafusion::object_store::ObjectStore;
use datafusion::physical_expr::{EquivalenceProperties, Partitioning, PhysicalExpr};
use datafusion::physical_plan::execution_plan::{Boundedness, EmissionType};
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    ChildrenPropertiesMode, DisplayAs, DisplayFormatType, ExecutionPlan, PlanProperties,
    ReplaceChildrenOptions,
};
use futures::future::try_join_all;
use futures::{StreamExt, TryStreamExt, stream};
use tokio::sync::Semaphore;

use super::failed;
use super::tiles::{StoredTiles, TileRef, load, projected};

/// Every two tiles of a strip of a stored frame. The plans that read it are built before the frame is
/// filled.
///
/// The columns are the strip, the block of the first tile and that of the second, then the fields of the
/// first tile and those of the second.
#[derive(Debug)]
pub struct TilePairs {
    stored: Arc<StoredTiles>,
    schema: SchemaRef,
    size: [usize; 3],
}

impl TilePairs {
    /// A box has this many blocks of the first tile, of the second, and strips.
    pub fn new(stored: Arc<StoredTiles>, schema: SchemaRef, size: [usize; 3]) -> TilePairs {
        TilePairs {
            stored,
            schema,
            size,
        }
    }
}

#[async_trait]
impl TableProvider for TilePairs {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }

    fn table_type(&self) -> TableType {
        TableType::Temporary
    }

    async fn scan(
        &self,
        _: &dyn Session,
        projection: Option<&[usize]>,
        _: &[Expr],
        _: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let (store, strips) = self.stored.strips()?;
        if strips.is_empty() {
            return exec_err!(
                "there are no rows to multiply, and a product of none that is computed in blocks is not \
                 built yet"
            );
        }
        let schema = Arc::clone(&self.schema);
        let pairs = ReadPairsExec::try_new(schema, store.clone(), strips.concat(), self.size)?;
        projected(Arc::new(pairs), projection)
    }
}

/// The blocks and strips of one partition.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TileBox {
    blocks: [Range<usize>; 2],
    strips: Range<usize>,
}

/// `0..count` in ranges of this many, of which the last can be shorter.
fn cut(count: usize, size: usize) -> impl Iterator<Item = Range<usize>> + Clone {
    let starts = (0..count).step_by(size);
    starts.map(move |start| start..count.min(start + size))
}

/// Loads every two tiles of each strip, in batches of one. The tiles of the next strip are loaded while those
/// of the last are multiplied, so it holds the tiles of two.
#[derive(Clone, Debug)]
pub struct ReadPairsExec {
    store: ObjectStoreUrl,
    /// Those of a strip are one after another, in the order of their blocks.
    tiles: Vec<TileRef>,
    /// The number of blocks of a strip.
    blocks: usize,
    size: [usize; 3],
    boxes: Vec<TileBox>,
    /// Whoever holds it is the box that is running.
    running: Arc<Semaphore>,
    properties: Arc<PlanProperties>,
}

impl ReadPairsExec {
    pub(super) fn try_new(
        schema: SchemaRef,
        store: ObjectStoreUrl,
        tiles: Vec<TileRef>,
        size: [usize; 3],
    ) -> Result<ReadPairsExec> {
        let blocks = tiles.iter().take_while(|tile| tile.strip == 0).count();
        let places = tiles.iter().enumerate();
        let mut places = places.map(|(i, tile)| (tile, [i / blocks.max(1), i % blocks.max(1)]));
        let is_there =
            |tile: &TileRef, at: [usize; 2]| [tile.strip, tile.block] == at.map(|i| i as i64);
        if blocks == 0
            || !tiles.len().is_multiple_of(blocks)
            || !places.all(|(tile, at)| is_there(tile, at))
        {
            return internal_err!("a strip does not have the tiles that others have");
        }
        let [first, second, strips] = size;
        if size.contains(&0) || schema.fields().len() < 3 {
            return internal_err!("boxes of {first} by {second} by {strips}");
        }
        let count = tiles.len() / blocks;
        let boxes = cut(blocks, first).flat_map(|one| {
            cut(blocks, second).flat_map(move |other| {
                let blocks = [one.clone(), other];
                cut(count, strips).map(move |strips| TileBox {
                    blocks: blocks.clone(),
                    strips,
                })
            })
        });
        let boxes: Vec<TileBox> = boxes.collect();
        let properties = PlanProperties::new(
            EquivalenceProperties::new(schema),
            Partitioning::UnknownPartitioning(boxes.len()),
            EmissionType::Incremental,
            Boundedness::Bounded,
        );
        Ok(ReadPairsExec {
            store,
            tiles,
            blocks,
            size,
            boxes,
            running: Arc::new(Semaphore::new(1)),
            properties: Arc::new(properties),
        })
    }

    pub(super) fn store(&self) -> &ObjectStoreUrl {
        &self.store
    }

    pub(super) fn tiles(&self) -> &[TileRef] {
        &self.tiles
    }

    pub(super) fn size(&self) -> [usize; 3] {
        self.size
    }

    /// The tiles that a box needs of a strip, each once.
    fn of_strip(&self, of: &TileBox, strip: usize) -> Vec<(usize, TileRef)> {
        let [one, other] = &of.blocks;
        let blocks = one
            .clone()
            .chain(other.clone().filter(|i| !one.contains(i)));
        let tiles = blocks.map(|block| (block, self.tiles[strip * self.blocks + block].clone()));
        tiles.collect()
    }
}

/// The row of each two tiles of a strip.
fn pairs(
    schema: &SchemaRef,
    [one, other]: &[Range<usize>; 2],
    strip: usize,
    tiles: &BTreeMap<usize, RecordBatch>,
) -> Vec<Result<RecordBatch>> {
    let pairs = one.clone().flat_map(|i| other.clone().map(move |j| (i, j)));
    let row = |(i, j)| {
        let places = [strip, i, j]
            .map(|place| -> ArrayRef { Arc::new(Int64Array::from_iter_values([place as i64])) });
        let tiles = [i, j].into_iter().flat_map(|block| tiles[&block].columns());
        let columns = places.into_iter().chain(tiles.cloned());
        Ok(RecordBatch::try_new(Arc::clone(schema), columns.collect())?)
    };
    pairs.map(row).collect()
}

impl DisplayAs for ReadPairsExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pairs = self.tiles.len() * self.blocks;
        let ([one, other, strips], boxes) = (self.size, self.boxes.len());
        write!(
            f,
            "ReadPairsExec: {pairs} pairs of tiles, in {boxes} boxes of {one} by {other} by {strips}"
        )
    }
}

impl ExecutionPlan for ReadPairsExec {
    fn name(&self) -> &'static str {
        "ReadPairsExec"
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
        let Some(of) = self.boxes.get(partition) else {
            return internal_err!("partition {partition} of {}", self.boxes.len());
        };
        let store = context.runtime_env().object_store(&self.store)?;
        let strips = of.strips.clone();
        let strips: Vec<_> = strips
            .map(|strip| (strip, self.of_strip(of, strip)))
            .collect();
        let (schema, blocks) = (self.schema(), of.blocks.clone());
        let rows = stream::iter(strips)
            .map(move |(strip, tiles)| {
                let store = Arc::clone(&store);
                // A task of its own, since a thread that multiplies does not ask for the next strip.
                done(SpawnedTask::spawn(load_strip(store, strip, tiles)))
            })
            .buffered(2)
            .map_ok(move |(strip, tiles)| stream::iter(pairs(&schema, &blocks, strip, &tiles)))
            .try_flatten();

        // It is let go when there are no more rows.
        let running = Arc::clone(&self.running);
        let running =
            async { Result::<_>::Ok((running.acquire_owned().await.map_err(failed)?, rows)) };
        let rows = stream::once(running)
            .map_ok(|running| {
                stream::try_unfold(running, |(running, mut rows)| async {
                    let row = rows.try_next().await?;
                    Ok(row.map(|row| (row, (running, rows))))
                })
            })
            .try_flatten();
        let stream = RecordBatchStreamAdapter::new(self.schema(), rows);
        Ok(Box::pin(stream))
    }
}

/// The tiles of a strip that a box needs, by their blocks.
type Strip = (usize, BTreeMap<usize, RecordBatch>);

async fn load_strip(
    store: Arc<dyn ObjectStore>,
    strip: usize,
    tiles: Vec<(usize, TileRef)>,
) -> Result<Strip> {
    let loaded = tiles.iter().map(|(_, tile)| load(store.as_ref(), tile));
    let loaded = try_join_all(loaded).await?;
    let blocks = tiles.iter().map(|(block, _)| *block);
    Ok((strip, blocks.zip(loaded).collect()))
}

async fn done(task: SpawnedTask<Result<Strip>>) -> Result<Strip> {
    task.join().await.map_err(failed)?
}
