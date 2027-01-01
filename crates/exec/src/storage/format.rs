//! What the files of a dataset are: Parquet, or Vortex if this build has it.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use arrow::array::RecordBatch;
use datafusion::config::TableParquetOptions;
use datafusion::datasource::file_format::FileFormat;
use datafusion::datasource::file_format::parquet::ParquetFormat;
use datafusion::parquet::arrow::ArrowWriter;
use datafusion::parquet::basic::{Compression, ZstdLevel};
use datafusion::parquet::file::properties::WriterProperties;
use serde::{Deserialize, Serialize};

use super::{Result, StorageError};

/// The format of the files of a dataset. All of them have the same one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Parquet,
    /// It needs the feature `vortex`. Without it, writing or opening such a dataset is an error.
    Vortex,
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.extension())
    }
}

impl FromStr for Format {
    type Err = StorageError;

    fn from_str(name: &str) -> Result<Format> {
        let mut formats = Format::ALL.into_iter();
        let format = formats.find(|format| format.extension() == name);
        format.ok_or_else(|| StorageError::NoSuchFormat(name.into()))
    }
}

impl Format {
    const ALL: [Format; 2] = [Format::Parquet, Format::Vortex];

    /// The ones that this build can read and write.
    pub fn in_this_build() -> impl Iterator<Item = Format> {
        let formats = Format::ALL.into_iter();
        formats.filter(|format| format.check().is_ok())
    }

    pub(super) fn is_default(&self) -> bool {
        *self == Format::default()
    }

    pub(super) fn extension(self) -> &'static str {
        match self {
            Format::Parquet => "parquet",
            Format::Vortex => "vortex",
        }
    }

    /// An error if this build cannot read it.
    pub(super) fn check(self) -> Result<()> {
        if self == Format::Vortex && cfg!(not(feature = "vortex")) {
            return Err(StorageError::NotInThisBuild(self));
        }
        Ok(())
    }

    /// A file of these rows. A row group of Parquet has at most `rows_in_a_group`.
    pub(super) async fn encode(
        self,
        rows: &RecordBatch,
        rows_in_a_group: usize,
    ) -> Result<Vec<u8>> {
        match self {
            Format::Parquet => {
                let properties = WriterProperties::builder()
                    .set_max_row_group_row_count(Some(rows_in_a_group))
                    .set_compression(Compression::ZSTD(ZstdLevel::default()))
                    .build();
                let mut writer = ArrowWriter::try_new(Vec::new(), rows.schema(), Some(properties))?;
                writer.write(rows)?;
                Ok(writer.into_inner()?)
            }
            #[cfg(feature = "vortex")]
            Format::Vortex => Ok(vortex::encode(rows).await?),
            #[cfg(not(feature = "vortex"))]
            Format::Vortex => Err(StorageError::NotInThisBuild(self)),
        }
    }

    /// How DataFusion reads the files.
    pub(super) fn reader(self) -> Result<Arc<dyn FileFormat>> {
        match self {
            Format::Parquet => {
                let mut parquet = TableParquetOptions::default();
                // A filter on a row field is evaluated first, so the entries of a row it drops are not
                // decoded.
                parquet.global.pushdown_filters = true;
                parquet.global.schema_force_view_types = false;
                Ok(Arc::new(ParquetFormat::default().with_options(parquet)))
            }
            #[cfg(feature = "vortex")]
            Format::Vortex => Ok(vortex::reader()),
            #[cfg(not(feature = "vortex"))]
            Format::Vortex => Err(StorageError::NotInThisBuild(self)),
        }
    }
}

#[cfg(feature = "vortex")]
mod vortex {
    use std::sync::Arc;

    use arrow::array::{AsArray, RecordBatch};
    use datafusion::datasource::file_format::FileFormat;
    use vortex::arrow::ArrowSessionExt;
    use vortex::error::VortexResult;
    use vortex::file::{WriteOptionsSessionExt, WriteStrategyBuilder};
    use vortex_datafusion::VortexFormat;

    use crate::df_ext::vortex::{expressions, session};

    /// About how many entries of a field are decoded together. The suites use tiny pieces, so that their
    /// small files have several.
    const ENTRIES_IN_A_PIECE: usize = if cfg!(test) { 4 } else { 1 << 18 };
    /// And at most this many rows, which is what Vortex does if it is not told.
    const ROWS_IN_A_PIECE: usize = 8192;

    pub fn encode(rows: &RecordBatch) -> impl Future<Output = VortexResult<Vec<u8>>> + Send {
        // Vortex counts rows, and one row can have a list of thousands.
        let lists = rows
            .columns()
            .iter()
            .filter_map(|column| column.as_list_opt::<i32>());
        let elements = lists.map(|list| {
            let offsets = list.value_offsets();
            offsets
                .last()
                .zip(offsets.first())
                .map_or(0, |(last, first)| last - first)
        });
        let elements = usize::try_from(elements.max().unwrap_or(0)).unwrap_or(0);
        let in_a_row = (elements / rows.num_rows().max(1)).max(1);
        let block = (ENTRIES_IN_A_PIECE / in_a_row).clamp(1, ROWS_IN_A_PIECE);
        let rows = rows.clone();
        async move {
            let session = session();
            let mut strategy =
                WriteStrategyBuilder::from_session(session).with_row_block_size(block);
            if cfg!(test) {
                strategy = strategy.with_data_block_target_bytes(None);
            }
            let schema = rows.schema();
            let array = session.arrow().from_arrow_record_batch(rows, &schema)?;
            let mut file = Vec::new();
            let options = session.write_options().with_strategy(strategy.build());
            options.write(&mut file, array.to_array_stream()).await?;
            Ok(file)
        }
    }

    pub fn reader() -> Arc<dyn FileFormat> {
        let format = VortexFormat::new(session().clone());
        Arc::new(format.with_expression_converter(expressions()))
    }
}
