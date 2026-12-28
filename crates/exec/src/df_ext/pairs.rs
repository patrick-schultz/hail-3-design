//! The products of stored tiles: a table with a row for each two tiles of a strip, and its operator, which
//! loads them.
//!
//! The rows are cut into boxes, and each box is a partition. A box has a range of blocks for the first tile,
//! a range for the second, and a range of strips. Whoever multiplies its tiles has every thread of the
//! process for it, so a process runs one box at a time.
//!
//! A filter by the strip and the two blocks says which pairs are needed. The others are not listed.
//!
//! Not built yet: a product of no rows, whose size nothing says.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use arrow::array::{ArrayRef, Int64Array, RecordBatch};
use arrow::buffer::BooleanBuffer;
use arrow::datatypes::SchemaRef;
use async_trait::async_trait;
use datafusion::catalog::{Session, TableProvider};
use datafusion::common::cast::as_boolean_array;
use datafusion::common::runtime::SpawnedTask;
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::common::{DFSchema, Result, exec_err, internal_err};
use datafusion::datasource::object_store::ObjectStoreUrl;
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::logical_expr::utils::conjunction;
use datafusion::logical_expr::{Expr, TableProviderFilterPushDown, TableType};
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

    /// Those that say which pairs are needed.
    fn supports_filters_pushdown(
        &self,
        filters: &[&Expr],
    ) -> Result<Vec<TableProviderFilterPushDown>> {
        let is_place = |name: &str| {
            let mut places = self.schema.fields().iter().take(PLACES);
            places.any(|place| place.name() == name)
        };
        let filters = filters.iter().map(|filter| {
            let mut read = filter.column_refs().into_iter();
            if !filter.is_volatile() && read.all(|column| is_place(&column.name)) {
                TableProviderFilterPushDown::Exact
            } else {
                TableProviderFilterPushDown::Unsupported
            }
        });
        Ok(filters.collect())
    }

    async fn scan(
        &self,
        session: &dyn Session,
        projection: Option<&[usize]>,
        filters: &[Expr],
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
        let mut pairs = ReadPairsExec::try_new(schema, store.clone(), strips.concat(), self.size)?;
        if let Some(filter) = conjunction(filters.iter().cloned()) {
            let places = pairs.places()?;
            let schema = DFSchema::try_from(places.schema())?;
            let filter = session.create_physical_expr(filter, &schema)?;
            let kept = filter.evaluate(&places)?.into_array(places.num_rows())?;
            // `NULL` is not true.
            let kept = as_boolean_array(&kept)?.iter();
            pairs = pairs.only(kept.map(|kept| kept == Some(true)).collect())?;
        }
        projected(Arc::new(pairs), projection)
    }
}

/// The first columns, which say which pair a row is: the strip and the two blocks.
const PLACES: usize = 3;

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
    /// Whether each pair is needed, in the order of the strips, then of the first tile. All of them are if
    /// there is nothing here.
    kept: Option<BooleanBuffer>,
    /// Those with a pair that is needed.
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
            kept: None,
            boxes,
            running: Arc::new(Semaphore::new(1)),
            properties: Arc::new(properties),
        })
    }

    /// The number of pairs, needed or not.
    pub(super) fn count(&self) -> usize {
        self.tiles.len() * self.blocks
    }

    pub(super) fn kept(&self) -> Option<&BooleanBuffer> {
        self.kept.as_ref()
    }

    /// The strip and the two blocks of each pair, needed or not.
    fn places(&self) -> Result<RecordBatch> {
        let every = 0..self.count();
        let blocks = self.blocks;
        let place = |of: &dyn Fn(usize) -> usize| -> ArrayRef {
            let places = every.clone().map(|pair| of(pair) as i64);
            Arc::new(Int64Array::from_iter_values(places))
        };
        let places = vec![
            place(&|pair| pair / (blocks * blocks)),
            place(&|pair| pair / blocks % blocks),
            place(&|pair| pair % blocks),
        ];
        let schema = self.schema().project(&[0, 1, 2])?;
        Ok(RecordBatch::try_new(schema.into(), places)?)
    }

    /// The same without the pairs that are not needed, and without the boxes that have none.
    pub(super) fn only(mut self, kept: BooleanBuffer) -> Result<ReadPairsExec> {
        if kept.len() != self.count() {
            return internal_err!("{} of {} pairs", kept.len(), self.count());
        }
        self.kept = Some(kept);
        let boxes = self.boxes.iter();
        let boxes = boxes.filter(|of| of.strips.clone().any(|i| !self.pairs(of, i).is_empty()));
        self.boxes = boxes.cloned().collect();
        let partitioning = Partitioning::UnknownPartitioning(self.boxes.len());
        let properties = PlanProperties::clone(&self.properties);
        self.properties = Arc::new(properties.with_partitioning(partitioning));
        Ok(self)
    }

    /// The pairs of blocks that a box needs of a strip.
    fn pairs(&self, of: &TileBox, strip: usize) -> Vec<[usize; 2]> {
        let [one, other] = &of.blocks;
        let pairs = one.clone().flat_map(|i| other.clone().map(move |j| [i, j]));
        let is_kept = |[i, j]: &[usize; 2]| {
            let pair = (strip * self.blocks + i) * self.blocks + j;
            self.kept.as_ref().is_none_or(|kept| kept.value(pair))
        };
        pairs.filter(is_kept).collect()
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

    /// The tiles that some pairs of a strip need, each once.
    fn of_strip(&self, pairs: &[[usize; 2]], strip: usize) -> Vec<(usize, TileRef)> {
        let blocks: BTreeSet<usize> = pairs.iter().flatten().copied().collect();
        let blocks = blocks.into_iter();
        let tiles = blocks.map(|block| (block, self.tiles[strip * self.blocks + block].clone()));
        tiles.collect()
    }
}

/// The rows of some pairs of tiles of a strip.
fn rows_of(schema: &SchemaRef, strip: &Strip) -> Vec<Result<RecordBatch>> {
    let Strip {
        strip,
        pairs,
        tiles,
    } = strip;
    let row = |&[i, j]: &[usize; 2]| {
        let places = [*strip, i, j]
            .map(|place| -> ArrayRef { Arc::new(Int64Array::from_iter_values([place as i64])) });
        let tiles = [i, j].into_iter().flat_map(|block| tiles[&block].columns());
        let columns = places.into_iter().chain(tiles.cloned());
        Ok(RecordBatch::try_new(Arc::clone(schema), columns.collect())?)
    };
    pairs.iter().map(row).collect()
}

impl DisplayAs for ReadPairsExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.count();
        let pairs = self.kept().map_or(count, BooleanBuffer::count_set_bits);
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
            .filter_map(|strip| {
                let pairs = self.pairs(of, strip);
                let tiles = self.of_strip(&pairs, strip);
                (!pairs.is_empty()).then_some((strip, pairs, tiles))
            })
            .collect();
        let schema = self.schema();
        let rows = stream::iter(strips)
            .map(move |(strip, pairs, tiles)| {
                let store = Arc::clone(&store);
                // A task of its own, since a thread that multiplies does not ask for the next strip.
                done(SpawnedTask::spawn(load_strip(store, strip, pairs, tiles)))
            })
            .buffered(2)
            .map_ok(move |strip| stream::iter(rows_of(&schema, &strip)))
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

/// The pairs of a strip that a box needs, and their tiles, by their blocks.
struct Strip {
    strip: usize,
    pairs: Vec<[usize; 2]>,
    tiles: BTreeMap<usize, RecordBatch>,
}

async fn load_strip(
    store: Arc<dyn ObjectStore>,
    strip: usize,
    pairs: Vec<[usize; 2]>,
    tiles: Vec<(usize, TileRef)>,
) -> Result<Strip> {
    let loaded = tiles.iter().map(|(_, tile)| load(store.as_ref(), tile));
    let loaded = try_join_all(loaded).await?;
    let blocks = tiles.iter().map(|(block, _)| *block);
    Ok(Strip {
        strip,
        pairs,
        tiles: blocks.zip(loaded).collect(),
    })
}

async fn done(task: SpawnedTask<Result<Strip>>) -> Result<Strip> {
    task.join().await.map_err(failed)?
}
