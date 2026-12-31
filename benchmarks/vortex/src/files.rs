//! Writing the same batch in each format, and reading a directory of files as a table.

use std::fs::{self, File};
use std::path::Path;
use std::sync::Arc;

use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
use datafusion::config::TableParquetOptions;
use datafusion::datasource::file_format::FileFormat;
use datafusion::datasource::file_format::parquet::ParquetFormat;
use datafusion::parquet::arrow::ArrowWriter;
use datafusion::parquet::basic::{Compression, ZstdLevel};
use datafusion::parquet::file::properties::WriterProperties;
use vortex::VortexSessionDefault;
use vortex::arrow::ArrowSessionExt;
use vortex::compressor::BtrBlocksCompressorBuilder;
use vortex::file::{WriteOptionsSessionExt, WriteStrategyBuilder};
use vortex::session::VortexSession;
use vortex_datafusion::{VortexFormat, VortexTableOptions};

/// How a file is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// As the prototype writes it.
    Parquet,
    /// The same without Zstd.
    ParquetRaw,
    /// With the settings that Vortex has, but for the rows in a block.
    Vortex,
    /// With `vortex.list`, the layout that keeps the offsets of lists apart from their elements.
    VortexLists,
    /// With Pco and Zstd, which make smaller files and are slower to read.
    VortexCompact,
}

pub const FORMS: [Form; 5] = [
    Form::Parquet,
    Form::ParquetRaw,
    Form::Vortex,
    Form::VortexLists,
    Form::VortexCompact,
];

impl Form {
    pub fn name(self) -> &'static str {
        match self {
            Form::Parquet => "parquet",
            Form::ParquetRaw => "parquet-raw",
            Form::Vortex => "vortex",
            Form::VortexLists => "vortex-lists",
            Form::VortexCompact => "vortex-compact",
        }
    }

    fn is_parquet(self) -> bool {
        matches!(self, Form::Parquet | Form::ParquetRaw)
    }

    fn extension(self) -> &'static str {
        if self.is_parquet() {
            "parquet"
        } else {
            "vortex"
        }
    }
}

/// `rows` is the size of a row group in Parquet, and `block` that of the smallest piece in Vortex.
pub async fn write(
    dir: &Path,
    i: usize,
    form: Form,
    batch: &RecordBatch,
    rows: usize,
    block: usize,
) {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(format!("part-{i:05}.{}", form.extension()));
    if form.is_parquet() {
        let compression = match form {
            Form::Parquet => Compression::ZSTD(ZstdLevel::default()),
            _ => Compression::UNCOMPRESSED,
        };
        let properties = WriterProperties::builder()
            .set_max_row_group_row_count(Some(rows))
            .set_compression(compression)
            .build();
        let file = File::create(path).unwrap();
        let mut writer = ArrowWriter::try_new(file, batch.schema(), Some(properties)).unwrap();
        writer.write(batch).unwrap();
        writer.close().unwrap();
        return;
    }
    let session = VortexSession::default();
    if form == Form::VortexLists {
        use vortex::editions::*;
        let lists = EditionInclusion::new(ComponentKind::Layout, "vortex.list", PREVIEW);
        session.editions().declare_inclusion(lists).unwrap();
        session.enable_edition(PREVIEW).unwrap();
    }
    let mut strategy = WriteStrategyBuilder::from_session(&session).with_row_block_size(block);
    if form == Form::VortexCompact {
        let builder = BtrBlocksCompressorBuilder::from_session(&session).with_compact();
        strategy = strategy.with_btrblocks_builder(builder);
    }
    let array = session
        .arrow()
        .from_arrow_record_batch(batch.clone(), &batch.schema())
        .unwrap();
    let mut file = tokio::fs::File::create(path).await.unwrap();
    let options = session.write_options().with_strategy(strategy.build());
    options
        .write(&mut file, array.to_array_stream())
        .await
        .unwrap();
}

pub fn format(form: Form, session: &VortexSession) -> Arc<dyn FileFormat> {
    if !form.is_parquet() {
        // How many pieces of a file each thread reads ahead, if not as many as Vortex does.
        let ahead = std::env::var("AHEAD")
            .ok()
            .map(|ahead| ahead.parse().unwrap());
        let mut options = VortexTableOptions::default();
        options.scan_concurrency = ahead;
        return Arc::new(VortexFormat::new_with_options(session.clone(), options));
    }
    let mut parquet = TableParquetOptions::default();
    parquet.global.pushdown_filters = true;
    parquet.global.schema_force_view_types = false;
    Arc::new(ParquetFormat::default().with_options(parquet))
}

pub fn extension(form: Form) -> String {
    format!(".{}", form.extension())
}

pub fn size(dir: &Path) -> u64 {
    let files = fs::read_dir(dir).unwrap();
    files
        .map(|file| file.unwrap().metadata().unwrap().len())
        .sum()
}

/// The schema that files are read with, which is the one they were written with.
pub fn schema(dir: &Path) -> SchemaRef {
    let first = fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
    use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(first).unwrap()).unwrap();
    Arc::clone(reader.schema())
}
