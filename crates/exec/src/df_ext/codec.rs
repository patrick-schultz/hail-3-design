//! Sending our aggregators to another process, by name, with the types of their arguments; and our
//! operators.

use std::sync::Arc;

use arrow::buffer::{BooleanBuffer, Buffer};
use arrow::datatypes::Schema;
#[cfg(not(feature = "vortex"))]
use datafusion::common::not_impl_err;
use datafusion::common::{DataFusionError, Result, ScalarValue, exec_datafusion_err, internal_err};
use datafusion::datasource::object_store::ObjectStoreUrl;
use datafusion::execution::TaskContext;
use datafusion::logical_expr::{AggregateUDF, ScalarUDF};
use datafusion::object_store::path::Path;
use datafusion::physical_plan::ExecutionPlan;
use datafusion_proto::physical_plan::{
    PhysicalExtensionCodec, PhysicalPlanDecodeContext, PhysicalProtoConverterExtension,
};
use datafusion_proto::protobuf;
use hail_core::aggregators::{
    Aggregator, each, over, resolve, scatter, tile_of_dot, tile_of_first,
};
use hail_core::types::HailType;
use prost::{Message, Oneof};
use serde::{Deserialize, Serialize};

use super::tiles::TileRef;
use super::{
    ExpandExec, InRow, InTasksExec, Named, OrderedUnionExec, OverRows, PackExec, RangesExec,
    ReadPairsExec, ReadTilesExec, Scratch, Sends, StoreTilesExec, aggregate_udf, failed,
    in_row_udf,
};

/// Sends what [`aggregate_udf`] and [`in_row_udf`] make. A session has every other function by name,
/// once [`register`](super::register) has given it ours. The operators it sends are
/// [`RangesExec`], [`OrderedUnionExec`], [`InTasksExec`], [`StoreTilesExec`], [`ReadTilesExec`],
/// [`ReadPairsExec`], [`ExpandExec`] and [`PackExec`], and a scan of Vortex files if this build has them.
#[derive(Debug)]
pub struct Codec;

#[derive(Serialize, Deserialize)]
struct Sent {
    args: Vec<String>,
    weighted: bool,
}

/// An operator without its inputs.
#[derive(Message)]
struct SentNode {
    #[prost(oneof = "Node", tags = "1, 2, 3, 4, 5, 6, 7, 8, 9")]
    node: Option<Node>,
}

#[derive(Oneof)]
enum Node {
    #[prost(message, tag = "1")]
    Ranges(SentRanges),
    #[prost(message, tag = "2")]
    Union(SentUnion),
    #[prost(message, tag = "3")]
    Tasks(SentTasks),
    #[prost(message, tag = "4")]
    Store(SentStore),
    #[prost(message, tag = "5")]
    Tiles(SentTiles),
    #[prost(message, tag = "6")]
    Pairs(SentPairs),
    #[prost(message, tag = "7")]
    Expand(SentExpand),
    #[prost(message, tag = "8")]
    Pack(SentPack),
    #[prost(message, boxed, tag = "9")]
    Vortex(Box<SentVortex>),
}

/// A scan of Vortex files: what DataFusion sends for a scan of any files, and the filter it was given.
#[derive(Message)]
pub(super) struct SentVortex {
    #[prost(message, optional, tag = "1")]
    pub files: Option<protobuf::FileScanExecConf>,
    #[prost(message, optional, tag = "2")]
    pub filter: Option<protobuf::PhysicalExprNode>,
}

/// A [`PackExec`].
#[derive(Message)]
struct SentPack {
    #[prost(uint64, repeated, tag = "1")]
    key: Vec<u64>,
    #[prost(uint64, tag = "2")]
    batch_size: u64,
}

/// An [`ExpandExec`].
#[derive(Message)]
struct SentExpand {
    #[prost(message, optional, tag = "1")]
    schema: Option<protobuf::Schema>,
    #[prost(message, repeated, tag = "2")]
    branches: Vec<SentBranch>,
}

#[derive(Message)]
struct SentBranch {
    #[prost(message, optional, tag = "1")]
    only: Option<protobuf::PhysicalExprNode>,
    #[prost(message, repeated, tag = "2")]
    columns: Vec<protobuf::PhysicalExprNode>,
}

/// A [`ReadPairsExec`]. It has every tile once, since a box shares its tiles with others.
#[derive(Message)]
struct SentPairs {
    #[prost(message, optional, tag = "1")]
    schema: Option<protobuf::Schema>,
    #[prost(string, tag = "2")]
    store: String,
    #[prost(message, optional, tag = "3")]
    tiles: Option<SentRefs>,
    #[prost(uint64, repeated, tag = "4")]
    size: Vec<u64>,
    /// A bit for each pair, or none if all of them are needed.
    #[prost(bytes = "vec", optional, tag = "5")]
    kept: Option<Vec<u8>>,
}

/// A [`StoreTilesExec`].
#[derive(Message)]
struct SentStore {
    #[prost(uint64, tag = "1")]
    rows: u64,
    #[prost(uint64, tag = "2")]
    cols: u64,
    #[prost(string, tag = "3")]
    store: String,
    #[prost(string, tag = "4")]
    directory: String,
}

/// A [`ReadTilesExec`].
#[derive(Message)]
struct SentTiles {
    #[prost(message, optional, tag = "1")]
    schema: Option<protobuf::Schema>,
    #[prost(string, tag = "2")]
    store: String,
    #[prost(message, repeated, tag = "3")]
    partitions: Vec<SentRefs>,
}

/// Where some tiles are.
#[derive(Message)]
struct SentRefs {
    #[prost(message, repeated, tag = "1")]
    tiles: Vec<SentRef>,
}

#[derive(Message)]
struct SentRef {
    #[prost(int64, tag = "1")]
    strip: i64,
    #[prost(int64, tag = "2")]
    block: i64,
    #[prost(string, tag = "3")]
    path: String,
    #[prost(uint64, tag = "4")]
    start: u64,
    #[prost(uint64, tag = "5")]
    end: u64,
}

impl SentRefs {
    fn new(tiles: &[TileRef]) -> SentRefs {
        let tiles = tiles.iter().map(|tile| SentRef {
            strip: tile.strip,
            block: tile.block,
            path: tile.path.clone(),
            start: tile.bytes.start,
            end: tile.bytes.end,
        });
        SentRefs {
            tiles: tiles.collect(),
        }
    }

    fn refs(self) -> Vec<TileRef> {
        let tiles = self.tiles.into_iter().map(|tile| TileRef {
            strip: tile.strip,
            block: tile.block,
            path: tile.path,
            bytes: tile.start..tile.end,
        });
        tiles.collect()
    }
}

/// An [`InTasksExec`].
#[derive(Message)]
struct SentTasks {
    #[prost(uint64, tag = "1")]
    count: u64,
}

/// An [`OrderedUnionExec`].
#[derive(Message)]
struct SentUnion {
    #[prost(uint64, repeated, tag = "1")]
    key: Vec<u64>,
}

/// A [`RangesExec`].
#[derive(Message)]
struct SentRanges {
    #[prost(uint64, repeated, tag = "1")]
    key: Vec<u64>,
    #[prost(message, repeated, tag = "2")]
    cuts: Vec<SentCut>,
    #[prost(uint64, optional, tag = "3")]
    rows_in_a_batch: Option<u64>,
}

#[derive(Message)]
struct SentCut {
    #[prost(message, repeated, tag = "1")]
    values: Vec<protobuf::ScalarValue>,
}

fn encode(named: &Named, to: &mut Vec<u8>) -> Result<()> {
    let args = named.aggregator.signature().args.iter();
    let sent = Sent {
        args: args.map(ToString::to_string).collect(),
        weighted: named.weighted,
    };
    serde_json::to_writer(to, &sent).map_err(failed)
}

fn decode(name: &str, from: &[u8]) -> Result<(Arc<dyn Aggregator>, bool)> {
    let unknown = || exec_datafusion_err!("there is no function {name}");
    if from.is_empty() {
        return Err(unknown());
    }
    let sent: Sent = serde_json::from_slice(from).map_err(failed)?;
    let args = sent.args.iter().map(|ty| ty.parse().map_err(failed));
    let args = args.collect::<Result<Vec<HailType>, DataFusionError>>()?;
    let aggregator = by_name(name, &args).ok_or_else(unknown)?;
    Ok((aggregator, sent.weighted))
}

fn elements(lists: &[HailType]) -> Option<Vec<HailType>> {
    let elements = lists.iter().map(|ty| match ty {
        HailType::Array(element) => Some(element.as_ref().clone()),
        _ => None,
    });
    elements.collect()
}

/// What [`tile_of_first`] is printed as.
pub const TILE_OF_FIRST: &str = "tile(first)";

/// What [`tile_of_dot`] is printed as.
pub const TILE_OF_DOT: &str = "tile(dot)";

/// The aggregator that is printed as `each(mean)`.
fn by_name(name: &str, args: &[HailType]) -> Option<Arc<dyn Aggregator>> {
    let scattered = name.strip_prefix("scatter(");
    if let Some(inner) = scattered.and_then(|name| name.strip_suffix(')')) {
        // The places, and how many there are, come before what is sent there.
        return by_name(inner, &elements(args.get(2..)?)?).map(scatter);
    }
    let at = name.strip_prefix("at(");
    if let Some(inner) = at.and_then(|name| name.strip_suffix(')')) {
        return by_name(inner, args.get(2..)?).map(hail_core::aggregators::at);
    }
    let combinators = [("over(", over as fn(_) -> _), ("each(", each)];
    for (combinator, combine) in combinators {
        let inner = name.strip_prefix(combinator);
        if let Some(inner) = inner.and_then(|name| name.strip_suffix(')')) {
            return by_name(inner, &elements(args)?).map(combine);
        }
    }
    match (name, args) {
        (TILE_OF_FIRST, [.., HailType::Array(value)]) => tile_of_first(value),
        (TILE_OF_DOT, _) => Some(tile_of_dot()),
        _ => resolve(name, args),
    }
}

impl PhysicalExtensionCodec for Codec {
    fn try_decode(
        &self,
        from: &[u8],
        inputs: &[Arc<dyn ExecutionPlan>],
        ctx: &TaskContext,
        converter: &dyn PhysicalProtoConverterExtension,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let columns = |key: &[u64]| {
            let key = key.iter().map(|&column| usize::try_from(column));
            key.collect::<Result<Vec<usize>, _>>().map_err(failed)
        };
        let sent = match SentNode::decode(from).map_err(failed)?.node {
            Some(Node::Ranges(sent)) => sent,
            Some(Node::Union(SentUnion { key })) => {
                let union = OrderedUnionExec::try_new(inputs.to_vec(), columns(&key)?)?;
                return Ok(Arc::new(union));
            }
            Some(Node::Tasks(SentTasks { count })) => {
                let [input] = inputs else {
                    return internal_err!("rows of {} inputs brought together", inputs.len());
                };
                let count = usize::try_from(count).map_err(failed)?;
                return Ok(Arc::new(InTasksExec::new(Arc::clone(input), count)));
            }
            Some(Node::Store(sent)) => {
                let [input] = inputs else {
                    return internal_err!("tiles stored from {} inputs", inputs.len());
                };
                let [rows, cols] = [sent.rows, sent.cols].map(usize::try_from);
                let directory = Path::parse(sent.directory).map_err(failed)?;
                let scratch = Scratch::new(ObjectStoreUrl::parse(sent.store)?, directory);
                let (rows, cols) = (rows.map_err(failed)?, cols.map_err(failed)?);
                let tiles = StoreTilesExec::try_new(Arc::clone(input), rows, cols, scratch)?;
                return Ok(Arc::new(tiles));
            }
            Some(Node::Tiles(sent)) => {
                let schema = sent.schema.unwrap_or_default();
                let schema = Schema::try_from(&schema).map_err(failed)?;
                let partitions = sent.partitions.into_iter().map(SentRefs::refs);
                let store = ObjectStoreUrl::parse(sent.store)?;
                let tiles = ReadTilesExec::try_new(schema.into(), store, partitions.collect())?;
                return Ok(Arc::new(tiles));
            }
            Some(Node::Pairs(sent)) => {
                let schema = sent.schema.unwrap_or_default();
                let schema = Schema::try_from(&schema).map_err(failed)?;
                let Ok(size) = <[usize; 3]>::try_from(columns(&sent.size)?) else {
                    return internal_err!("a box of {} sides", sent.size.len());
                };
                let store = ObjectStoreUrl::parse(sent.store)?;
                let tiles = sent.tiles.unwrap_or_default().refs();
                let pairs = ReadPairsExec::try_new(schema.into(), store, tiles, size)?;
                let Some(kept) = sent.kept else {
                    return Ok(Arc::new(pairs));
                };
                if kept.len() != pairs.count().div_ceil(8) {
                    return internal_err!("{} bytes for {} pairs", kept.len(), pairs.count());
                }
                let kept = BooleanBuffer::new(Buffer::from_vec(kept), 0, pairs.count());
                return Ok(Arc::new(pairs.only(kept)?));
            }
            Some(Node::Expand(sent)) => {
                let [input] = inputs else {
                    return internal_err!("the rows of {} inputs were sent", inputs.len());
                };
                let schema = sent.schema.unwrap_or_default();
                let schema = Schema::try_from(&schema).map_err(failed)?;
                let (from, decoding) = (input.schema(), PhysicalPlanDecodeContext::new(ctx, self));
                let expr = |expr: &_| converter.proto_to_physical_expr(expr, &from, &decoding);
                let branches = sent.branches.iter().map(|branch| {
                    Ok(Sends {
                        only: expr(&branch.only.clone().unwrap_or_default())?,
                        columns: branch.columns.iter().map(expr).collect::<Result<_>>()?,
                    })
                });
                let branches = branches.collect::<Result<_>>()?;
                let expand = ExpandExec::new(Arc::clone(input), branches, schema.into());
                return Ok(Arc::new(expand));
            }
            Some(Node::Pack(SentPack { key, batch_size })) => {
                let [input] = inputs else {
                    return internal_err!("lists of the rows of {} inputs", inputs.len());
                };
                let batch_size = usize::try_from(batch_size).map_err(failed)?;
                let pack = PackExec::try_new(Arc::clone(input), columns(&key)?, batch_size)?;
                return Ok(Arc::new(pack));
            }
            #[cfg(feature = "vortex")]
            Some(Node::Vortex(sent)) => {
                let decoding = PhysicalPlanDecodeContext::new(ctx, self);
                return super::vortex::receive(*sent, &decoding, converter);
            }
            #[cfg(not(feature = "vortex"))]
            Some(Node::Vortex(_)) => {
                return not_impl_err!("this worker was built without Vortex");
            }
            None => return internal_err!("an operator that is not known here was sent"),
        };
        let [input] = inputs else {
            return internal_err!("ranges of {} inputs", inputs.len());
        };
        let key = columns(&sent.key)?;
        let cuts = sent.cuts.iter().map(|cut| {
            let values = cut.values.iter().map(ScalarValue::try_from);
            values.collect::<Result<_, _>>().map_err(failed)
        });
        let cuts = cuts.collect::<Result<_>>()?;
        let rows = sent.rows_in_a_batch.map(usize::try_from);
        let rows = rows.transpose().map_err(failed)?;
        let ranges = RangesExec::try_new(Arc::clone(input), key, cuts)?;
        Ok(Arc::new(ranges.with_rows_in_a_batch(rows)))
    }

    fn try_encode(
        &self,
        node: Arc<dyn ExecutionPlan>,
        to: &mut Vec<u8>,
        converter: &dyn PhysicalProtoConverterExtension,
    ) -> Result<()> {
        let columns = |key: &[usize]| key.iter().map(|&column| column as u64).collect();
        let mut send = |node| SentNode { node: Some(node) }.encode(to).map_err(failed);
        #[cfg(feature = "vortex")]
        if let Some(scan) = super::vortex::send(node.as_ref(), self, converter)? {
            return send(Node::Vortex(Box::new(scan)));
        }
        if let Some(union) = node.downcast_ref::<OrderedUnionExec>() {
            let key = columns(union.key());
            return send(Node::Union(SentUnion { key }));
        }
        if let Some(pack) = node.downcast_ref::<PackExec>() {
            return send(Node::Pack(SentPack {
                key: columns(pack.key()),
                batch_size: pack.batch_size() as u64,
            }));
        }
        if let Some(tasks) = node.downcast_ref::<InTasksExec>() {
            let count = tasks.count() as u64;
            return send(Node::Tasks(SentTasks { count }));
        }
        if let Some(tiles) = node.downcast_ref::<StoreTilesExec>() {
            let ([rows, cols], scratch) = (tiles.size(), tiles.scratch());
            return send(Node::Store(SentStore {
                rows: rows as u64,
                cols: cols as u64,
                store: scratch.store.as_str().into(),
                directory: scratch.directory.as_ref().into(),
            }));
        }
        if let Some(tiles) = node.downcast_ref::<ReadTilesExec>() {
            let schema = protobuf::Schema::try_from(tiles.schema().as_ref()).map_err(failed)?;
            let partitions = tiles.partitions().iter();
            return send(Node::Tiles(SentTiles {
                schema: Some(schema),
                store: tiles.store().as_str().into(),
                partitions: partitions.map(|tiles| SentRefs::new(tiles)).collect(),
            }));
        }
        if let Some(pairs) = node.downcast_ref::<ReadPairsExec>() {
            let schema = protobuf::Schema::try_from(pairs.schema().as_ref()).map_err(failed)?;
            return send(Node::Pairs(SentPairs {
                schema: Some(schema),
                store: pairs.store().as_str().into(),
                tiles: Some(SentRefs::new(pairs.tiles())),
                size: columns(&pairs.size()),
                kept: pairs.kept().map(|kept| kept.sliced().to_vec()),
            }));
        }
        if let Some(expand) = node.downcast_ref::<ExpandExec>() {
            let schema = protobuf::Schema::try_from(expand.schema().as_ref()).map_err(failed)?;
            let expr = |expr: &_| converter.physical_expr_to_proto(expr, self);
            let branches = expand.branches().iter().map(|branch| {
                Ok(SentBranch {
                    only: Some(expr(&branch.only)?),
                    columns: branch.columns.iter().map(expr).collect::<Result<_>>()?,
                })
            });
            return send(Node::Expand(SentExpand {
                schema: Some(schema),
                branches: branches.collect::<Result<_>>()?,
            }));
        }
        let Some(ranges) = node.downcast_ref::<RangesExec>() else {
            return internal_err!("{} cannot be sent", node.name());
        };
        let cuts = ranges.cuts().iter().map(|cut| {
            let values = cut.iter().map(protobuf::ScalarValue::try_from);
            let values = values.collect::<Result<_, _>>().map_err(failed)?;
            Ok(SentCut { values })
        });
        send(Node::Ranges(SentRanges {
            key: columns(ranges.key()),
            cuts: cuts.collect::<Result<_>>()?,
            rows_in_a_batch: ranges.rows_in_a_batch().map(|rows| rows as u64),
        }))
    }

    fn try_encode_udf(&self, function: &ScalarUDF, to: &mut Vec<u8>) -> Result<()> {
        match function.inner().downcast_ref::<InRow>() {
            Some(InRow(named)) => encode(named, to),
            None => Ok(()),
        }
    }

    fn try_decode_udf(&self, name: &str, from: &[u8]) -> Result<Arc<ScalarUDF>> {
        let (aggregator, weighted) = decode(name, from)?;
        Ok(Arc::new(in_row_udf(name.into(), aggregator, weighted)))
    }

    fn try_encode_udaf(&self, function: &AggregateUDF, to: &mut Vec<u8>) -> Result<()> {
        match function.inner().downcast_ref::<OverRows>() {
            Some(OverRows(named)) => encode(named, to),
            None => Ok(()),
        }
    }

    fn try_decode_udaf(&self, name: &str, from: &[u8]) -> Result<Arc<AggregateUDF>> {
        let (aggregator, weighted) = decode(name, from)?;
        Ok(Arc::new(aggregate_udf(name.into(), aggregator, weighted)))
    }
}
