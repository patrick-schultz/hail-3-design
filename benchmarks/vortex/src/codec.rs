//! Sending a scan of Vortex files to another process, which Vortex has no code for. The files, the
//! projection and the order go as DataFusion sends them for any scan of files, then the filter.

use std::sync::Arc;

use datafusion::common::{DataFusionError, Result, internal_datafusion_err};
use datafusion::config::ConfigOptions;
use datafusion::datasource::physical_plan::{FileScanConfig, FileSource};
use datafusion::datasource::source::DataSourceExec;
use datafusion::execution::TaskContext;
use datafusion::logical_expr::{AggregateUDF, ScalarUDF};
use datafusion::physical_plan::ExecutionPlan;
use datafusion_proto::physical_plan::from_proto::{
    parse_protobuf_file_scan_config, parse_table_schema_from_proto,
};
use datafusion_proto::physical_plan::to_proto::serialize_file_scan_config;
use datafusion_proto::physical_plan::{
    PhysicalExtensionCodec, PhysicalPlanDecodeContext, PhysicalProtoConverterExtension,
};
use datafusion_proto::protobuf;
use hail_exec::df_ext::Codec;
use prost::Message;
use vortex::session::VortexSession;
use vortex_datafusion::VortexSource;

const MARK: &[u8] = b"vortex";

#[derive(Message)]
struct Sent {
    #[prost(message, optional, tag = "1")]
    files: Option<protobuf::FileScanExecConf>,
    #[prost(message, optional, tag = "2")]
    filter: Option<protobuf::PhysicalExprNode>,
}

/// The codec of the prototype, which also sends a scan of Vortex files.
#[derive(Debug)]
pub struct WithVortex(pub VortexSession);

fn failed(error: impl std::error::Error + Send + Sync + 'static) -> DataFusionError {
    DataFusionError::External(Box::new(error))
}

impl PhysicalExtensionCodec for WithVortex {
    fn try_decode(
        &self,
        from: &[u8],
        inputs: &[Arc<dyn ExecutionPlan>],
        ctx: &TaskContext,
        converter: &dyn PhysicalProtoConverterExtension,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let Some(sent) = from.strip_prefix(MARK) else {
            return Codec.try_decode(from, inputs, ctx, converter);
        };
        let sent = Sent::decode(sent).map_err(failed)?;
        let files = sent
            .files
            .ok_or_else(|| internal_datafusion_err!("a scan of no files"))?;
        let table = parse_table_schema_from_proto(&files)?;
        let decoding = PhysicalPlanDecodeContext::new(ctx, self);
        let filter = sent.filter.map(|filter| {
            converter.proto_to_physical_expr(&filter, table.table_schema(), &decoding)
        });
        let mut source: Arc<dyn FileSource> = Arc::new(VortexSource::new(table, self.0.clone()));
        if let Some(filter) = filter.transpose()? {
            let pushed = source.try_pushdown_filters(vec![filter], &ConfigOptions::default())?;
            source = pushed.updated_node.unwrap_or(source);
        }
        let files = parse_protobuf_file_scan_config(&files, &decoding, converter, source)?;
        Ok(DataSourceExec::from_data_source(files))
    }

    fn try_encode(
        &self,
        node: Arc<dyn ExecutionPlan>,
        to: &mut Vec<u8>,
        converter: &dyn PhysicalProtoConverterExtension,
    ) -> Result<()> {
        let scan = node.downcast_ref::<DataSourceExec>();
        let files = scan.and_then(|scan| scan.data_source().downcast_ref::<FileScanConfig>());
        let source = files.and_then(|files| files.file_source().downcast_ref::<VortexSource>());
        let (Some(files), Some(source)) = (files, source) else {
            return Codec.try_encode(node, to, converter);
        };
        let filter = source.predicate();
        let filter = filter.map(|filter| converter.physical_expr_to_proto(filter, self));
        let sent = Sent {
            files: Some(serialize_file_scan_config(files, self, converter)?),
            filter: filter.transpose()?,
        };
        to.extend_from_slice(MARK);
        sent.encode(to).map_err(failed)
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
