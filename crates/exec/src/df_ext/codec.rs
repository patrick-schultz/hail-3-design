//! Sending our aggregators to another process: by name, with the types of their arguments.

use std::sync::Arc;

use datafusion::common::{DataFusionError, Result, exec_datafusion_err, internal_err};
use datafusion::execution::TaskContext;
use datafusion::logical_expr::{AggregateUDF, ScalarUDF};
use datafusion::physical_plan::ExecutionPlan;
use datafusion_proto::physical_plan::{PhysicalExtensionCodec, PhysicalProtoConverterExtension};
use hail_core::aggregators::{Aggregator, each, over, resolve};
use hail_core::types::HailType;
use serde::{Deserialize, Serialize};

use super::{InRow, Named, OverRows, aggregate_udf, failed, in_row_udf};

/// Sends what [`aggregate_udf`] and [`in_row_udf`] make. A session has every other function by name,
/// once [`register`](super::register) has given it ours. Our plan node is not sent yet.
#[derive(Debug)]
pub struct Codec;

#[derive(Serialize, Deserialize)]
struct Sent {
    args: Vec<String>,
    weighted: bool,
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

/// The aggregator that is printed as `each(mean)`.
fn by_name(name: &str, args: &[HailType]) -> Option<Arc<dyn Aggregator>> {
    let combinators = [("over(", over as fn(_) -> _), ("each(", each)];
    for (combinator, combine) in combinators {
        let inner = name.strip_prefix(combinator);
        if let Some(inner) = inner.and_then(|name| name.strip_suffix(')')) {
            let elements = args.iter().map(|ty| match ty {
                HailType::Array(element) => Some(element.as_ref().clone()),
                _ => None,
            });
            let elements = elements.collect::<Option<Vec<_>>>()?;
            return by_name(inner, &elements).map(combine);
        }
    }
    resolve(name, args)
}

impl PhysicalExtensionCodec for Codec {
    fn try_decode(
        &self,
        _: &[u8],
        _: &[Arc<dyn ExecutionPlan>],
        _: &TaskContext,
        _: &dyn PhysicalProtoConverterExtension,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        internal_err!("no plan node of ours was sent")
    }

    fn try_encode(
        &self,
        node: Arc<dyn ExecutionPlan>,
        _: &mut Vec<u8>,
        _: &dyn PhysicalProtoConverterExtension,
    ) -> Result<()> {
        internal_err!("{} cannot be sent", node.name())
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
