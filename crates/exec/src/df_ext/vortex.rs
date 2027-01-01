//! Scans of Vortex files: the session they share, and sending one to another process, which Vortex has no
//! code for.

use std::sync::{Arc, LazyLock};

use datafusion::common::config::ConfigOptions;
use datafusion::common::{Result, internal_datafusion_err};
use datafusion::datasource::physical_plan::{FileScanConfig, FileSource};
use datafusion::datasource::source::DataSourceExec;
use datafusion::physical_plan::ExecutionPlan;
use datafusion_proto::physical_plan::from_proto::{
    parse_protobuf_file_scan_config, parse_table_schema_from_proto,
};
use datafusion_proto::physical_plan::to_proto::serialize_file_scan_config;
use datafusion_proto::physical_plan::{
    PhysicalExtensionCodec, PhysicalPlanDecodeContext, PhysicalProtoConverterExtension,
};
use vortex::VortexSessionDefault;
use vortex::io::session::RuntimeSessionExt;
use vortex::session::VortexSession;
use vortex_datafusion::VortexSource;

use super::codec::SentVortex;

/// What Vortex knows of encodings and layouts. Its work runs on whichever runtime runs the plan.
pub fn session() -> &'static VortexSession {
    static SESSION: LazyLock<VortexSession> =
        LazyLock::new(|| VortexSession::default().with_tokio());
    &SESSION
}

/// A scan of Vortex files as it is sent, or nothing for any other operator.
pub(super) fn send(
    node: &dyn ExecutionPlan,
    codec: &dyn PhysicalExtensionCodec,
    converter: &dyn PhysicalProtoConverterExtension,
) -> Result<Option<SentVortex>> {
    let scan = node.downcast_ref::<DataSourceExec>();
    let files = scan.and_then(|scan| scan.data_source().downcast_ref::<FileScanConfig>());
    let source = files.and_then(|files| files.file_source().downcast_ref::<VortexSource>());
    let (Some(files), Some(source)) = (files, source) else {
        return Ok(None);
    };
    let filter = source.predicate();
    let filter = filter.map(|filter| converter.physical_expr_to_proto(filter, codec));
    Ok(Some(SentVortex {
        files: Some(serialize_file_scan_config(files, codec, converter)?),
        filter: filter.transpose()?,
    }))
}

pub(super) fn receive(
    sent: SentVortex,
    decoding: &PhysicalPlanDecodeContext<'_>,
    converter: &dyn PhysicalProtoConverterExtension,
) -> Result<Arc<dyn ExecutionPlan>> {
    let files = sent.files;
    let files = files.ok_or_else(|| internal_datafusion_err!("a scan of no files was sent"))?;
    let table = parse_table_schema_from_proto(&files)?;
    let schema = Arc::clone(table.table_schema());
    let mut source: Arc<dyn FileSource> = Arc::new(VortexSource::new(table, session().clone()));
    if let Some(filter) = sent.filter {
        let filter = converter.proto_to_physical_expr(&filter, &schema, decoding)?;
        let pushed = source.try_pushdown_filters(vec![filter], &ConfigOptions::default())?;
        let with_filter = pushed.updated_node;
        source = with_filter.ok_or_else(|| internal_datafusion_err!("a filter was not taken"))?;
    }
    let files = parse_protobuf_file_scan_config(&files, decoding, converter, source)?;
    Ok(DataSourceExec::from_data_source(files))
}
