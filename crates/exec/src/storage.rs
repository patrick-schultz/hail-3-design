//! Stored datasets: writing one, opening one, and scanning its frames.
//!
//! A dataset is a directory with a `dataset.json`, which describes it, and a directory of files for each
//! dimension that has rows. They are Parquet files, or Vortex files if the description says so:
//!
//! ```text
//! mt/dataset.json
//! mt/row/part-00000.parquet     the row fields, and each entry field as a list along the columns
//! mt/col/part-00000.parquet
//! ```
//!
//! So the frames that share rows are read by one scan of one table. This is a format to start with,
//! and not the one on the storage page.
//!
//! The rows of a VDS are cut into strips, which are stretches of its genome. Strip `i` is file `i` of the
//! rows, and of two more directories:
//!
//! ```text
//! vds/calls/part-00000.parquet       a row for each call: strip, col, row, and its fields
//! vds/reference/part-00000.parquet   a row for each block: strip, col, both ends, and its fields
//! ```
//!
//! Not built yet: writing the result of an action; boxes; entries in column blocks, so a scan reads every
//! column of a row; more than one contig.

mod format;
mod strips;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, PathBuf};
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Int64Array, RecordBatch};
use arrow::compute::SortOptions;
use arrow::datatypes::SchemaRef;
use arrow::error::ArrowError;
use arrow::row::{OwnedRow, RowConverter, SortField};
use async_trait::async_trait;
use datafusion::catalog::{Session, TableProvider};
use datafusion::common::{
    DataFusionError, Result as DfResult, ScalarValue, exec_err, internal_err,
};
use datafusion::datasource::listing::{
    ListingOptions, ListingTable, ListingTableConfig, ListingTableUrl, PartitionedFile,
};
use datafusion::datasource::physical_plan::{FileGroup, FileScanConfig, FileScanConfigBuilder};
use datafusion::datasource::provider_as_source;
use datafusion::datasource::source::DataSourceExec;
use datafusion::logical_expr::{
    Expr, LogicalPlan, LogicalPlanBuilder, TableProviderFilterPushDown, TableType,
};
use datafusion::object_store::{
    Error as StoreError, ObjectStore, ObjectStoreExt, PutMode, PutPayload,
};
use datafusion::parquet::errors::ParquetError;
use datafusion::physical_expr::Partitioning;
use datafusion::physical_expr::expressions::Column;
use datafusion::physical_plan::ExecutionPlan;
use datafusion::physical_plan::projection::{ProjectionExec, ProjectionExpr};
use hail_core::frames::{
    Cuts, Dimension, DimensionKind, Frame, FrameError, FrameKind, Key, ReadStrips, Scheduled,
    ScheduledKind, SourceId,
};
use hail_core::layout::{
    self, Coord, Layout, LayoutError, Level, Rows, Stored, StoredField, schema,
};
use hail_core::schedule::Metadata;
use hail_core::types::{HailType, Name, Value, from_arrow, key_order, to_arrow};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::df_ext::column;
use crate::df_ext::{ENTRIES_IN_A_BATCH, PackExec, RangesExec};
use crate::lower::Source;

pub use format::Format;
pub use strips::{NewSparse, NewStrips};
use strips::{STRIP, Strips};

const DESCRIPTION: &str = "dataset.json";

/// How many rows are decoded together, and skipped together if a filter drops them all.
const ROWS_IN_A_GROUP: usize = 4096;
/// The same for calls and reference blocks, which are short.
const SPARSE_ROWS_IN_A_GROUP: usize = 1 << 20;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("there is no dataset at {0}")]
    NotFound(String),
    #[error("there is a dataset at {0} already")]
    AlreadyExists(String),
    #[error("the dataset at {0} was replaced since it was read")]
    Replaced(String),
    #[error("the dataset has no frame called {0}")]
    NoSuchFrame(Name),
    #[error("{0} is not a path or a URL")]
    BadPath(String),
    #[error("nothing gives the coordinates of the dimension {0}")]
    NoCoordinates(Name),
    #[error("there is no column {0}")]
    MissingColumn(Name),
    #[error("a row of {field} has {found}, and the dimension {over} has {expected} coordinates")]
    WrongLength {
        field: Name,
        found: String,
        over: Name,
        expected: usize,
    },
    #[error("{0} is not sorted by its key")]
    NotSorted(Name),
    #[error("{0} cannot be stored in strips: {1}")]
    NotInStrips(Name, String),
    #[error("{0} is not a key of type {1}")]
    BadKey(String, HailType),
    #[error("there is no format called {0}")]
    NoSuchFormat(Name),
    #[error("this build of Hail has no support for {0} files")]
    NotInThisBuild(Format),
    #[error("the description of the dataset cannot be read: {0}")]
    BadDescription(#[from] serde_json::Error),
    #[error(transparent)]
    Layout(#[from] LayoutError),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error(transparent)]
    Arrow(#[from] ArrowError),
    #[error(transparent)]
    Parquet(#[from] ParquetError),
    #[cfg(feature = "vortex")]
    #[error(transparent)]
    Vortex(#[from] ::vortex::error::VortexError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    DataFusion(#[from] DataFusionError),
}

type Result<T, E = StorageError> = std::result::Result<T, E>;

/// A frame, and which files hold it. Its roles have the names of its dimensions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFrame {
    /// The dimension whose rows the frame is in.
    pub top: Name,
    /// The other dimension of the frame, if it has two. Its fields are then lists along it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested: Option<Name>,
    #[serde(with = "fields")]
    pub fields: Vec<(Name, HailType)>,
}

/// A type is stored as it prints.
mod fields {
    use super::{HailType, Name};
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub fn serialize<S: Serializer>(fields: &[(Name, HailType)], to: S) -> Result<S::Ok, S::Error> {
        let fields = fields.iter().map(|(name, ty)| (name, ty.to_string()));
        fields.collect::<Vec<_>>().serialize(to)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        from: D,
    ) -> Result<Vec<(Name, HailType)>, D::Error> {
        let fields = Vec::<(Name, String)>::deserialize(from)?.into_iter();
        let read = |(name, ty): (Name, String)| Ok((name, ty.parse().map_err(D::Error::custom)?));
        fields.map(read).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredDimension {
    count: usize,
    /// The fields its coordinates are sorted by, or none.
    key: Vec<Name>,
    /// Whether two coordinates have the same key.
    ties: bool,
    /// What each field of the files takes in memory.
    bytes: BTreeMap<Name, u64>,
    /// The keys of the first and the last row of each file, or nothing if it has no rows.
    files: Vec<Option<[Vec<serde_json::Value>; 2]>>,
}

/// The first and the last key of a file.
type Ends = [Vec<Value>; 2];

/// What `dataset.json` holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Description {
    /// Another one for every dataset written.
    version: Name,
    #[serde(default, skip_serializing_if = "Format::is_default")]
    format: Format,
    dimensions: BTreeMap<Name, StoredDimension>,
    frames: BTreeMap<Name, StoredFrame>,
    /// The column key of a matrix table, which says nothing about the order of the columns.
    col_key: Vec<Name>,
    /// The sparse frames of a VDS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    strips: Option<Strips>,
}

impl Description {
    /// The layout of the files of a dimension. The columns of a file are those of its schema.
    fn layout(&self, top: &Name) -> Layout {
        let frames = self.frames.values().filter(|frame| frame.top == *top);
        let fields = frames.flat_map(|frame| {
            let nested = frame.nested.iter().map(|over| (over.clone(), Level::Dense));
            let nested: Vec<_> = nested.collect();
            frame.fields.iter().map(move |(name, ty)| StoredField {
                name: name.clone(),
                value: ty.clone(),
                nested: nested.clone(),
                fill: None,
                stored: Stored::Column,
            })
        });
        let mut strips = self.strips.iter();
        let coordinates = if strips.any(|strips| strips.rows == *top) {
            vec![(STRIP.into(), Coord::Position), (top.clone(), Coord::Flat)]
        } else {
            vec![(top.clone(), Coord::Position)]
        };
        Layout {
            top: coordinates,
            rows: Rows::Every,
            fields: fields.collect(),
        }
    }

    /// The type of each field of the key of a dimension.
    fn key_types(&self, dimension: &Name) -> Result<Vec<HailType>> {
        let fields = self.layout(dimension).fields;
        let key = self.dimensions[dimension].key.iter().map(|name| {
            let mut fields = fields.iter();
            let field = fields.find(|field| field.name == *name);
            let field = field.ok_or_else(|| StorageError::MissingColumn(name.clone()))?;
            Ok(field.value.clone())
        });
        key.collect()
    }

    /// The ends of each file of a dimension.
    fn ends(&self, dimension: &Name) -> Result<Vec<Option<Ends>>> {
        let types = self.key_types(dimension)?;
        let key = |key: &Vec<serde_json::Value>| {
            let fields = types.iter().zip(key);
            let key = fields.map(|(ty, value)| from_json(ty, value));
            key.collect::<Result<Vec<Value>>>()
        };
        let ends = |ends: &Option<[Vec<serde_json::Value>; 2]>| {
            let ends = ends.as_ref();
            ends.map(|[first, last]| Ok([key(first)?, key(last)?]))
                .transpose()
        };
        self.dimensions[dimension].files.iter().map(ends).collect()
    }
}

/// A value of a type that a key can have.
fn to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Bool(value) => (*value).into(),
        Value::Int32(value) => (*value).into(),
        Value::Int64(value) => (*value).into(),
        Value::Str(value) => value.as_ref().into(),
        _ => serde_json::Value::Null,
    }
}

fn from_json(ty: &HailType, value: &serde_json::Value) -> Result<Value> {
    let read = match ty {
        _ if value.is_null() => Some(Value::NA),
        HailType::Bool => value.as_bool().map(Value::Bool),
        HailType::Int32 => {
            let value = value.as_i64().and_then(|value| i32::try_from(value).ok());
            value.map(Value::Int32)
        }
        HailType::Int64 => value.as_i64().map(Value::Int64),
        HailType::Str => value.as_str().map(|value| Value::Str(value.into())),
        _ => None,
    };
    read.ok_or_else(|| StorageError::BadKey(value.to_string(), ty.clone()))
}

/// A dataset to write.
#[derive(Clone, Debug)]
pub struct NewDataset {
    pub format: Format,
    pub frames: BTreeMap<Name, StoredFrame>,
    /// The fields that the coordinates of a dimension are sorted by. One with no key is not here.
    pub keys: BTreeMap<Name, Vec<Name>>,
    pub col_key: Vec<Name>,
    /// For each dimension the rows of its frames, one batch for each file. The coordinates are the
    /// places of the rows, and are not in the batches.
    pub files: BTreeMap<Name, Vec<RecordBatch>>,
    /// The sparse frames of a VDS. There is then a file of its rows for each strip.
    pub strips: Option<NewStrips>,
}

/// A path or a URL, as the URL of a directory.
pub(crate) fn directory(path: &str) -> Result<ListingTableUrl> {
    let bad = || StorageError::BadPath(path.to_string());
    let url = if path.contains("://") {
        Url::parse(&format!("{}/", path.trim_end_matches('/'))).map_err(|_| bad())?
    } else {
        // A store takes no `..` in a path.
        let mut absolute = PathBuf::new();
        for part in std::path::absolute(path).map_err(|_| bad())?.components() {
            match part {
                Component::ParentDir => _ = absolute.pop(),
                part => absolute.push(part),
            }
        }
        Url::from_directory_path(absolute).map_err(|()| bad())?
    };
    Ok(ListingTableUrl::try_new(url, None)?)
}

/// The object store that has a path.
pub trait Stores: Send + Sync {
    fn store(&self, url: &ListingTableUrl) -> Result<Arc<dyn ObjectStore>, DataFusionError>;
}

/// Write a dataset where there is none.
///
/// The files are complete before `dataset.json` is written, so a write that fails leaves no dataset.
pub async fn write(stores: &dyn Stores, path: &str, dataset: &NewDataset) -> Result<()> {
    let url = directory(path)?;
    let store = stores.store(&url)?;
    let at = url.prefix().clone().join(DESCRIPTION);
    match store.head(&at).await {
        Ok(_) => return Err(StorageError::AlreadyExists(path.to_string())),
        Err(StoreError::NotFound { .. }) => {}
        Err(error) => return Err(error.into()),
    }

    let mut description = Description {
        version: uuid::Uuid::new_v4().to_string().into(),
        format: dataset.format,
        dimensions: BTreeMap::new(),
        frames: dataset.frames.clone(),
        col_key: dataset.col_key.clone(),
        strips: None,
    };
    for (dimension, files) in &dataset.files {
        let key = dataset.keys.get(dimension).cloned().unwrap_or_default();
        let stored = StoredDimension {
            count: files.iter().map(RecordBatch::num_rows).sum(),
            ties: check_order(dimension, &key, files)?,
            key,
            bytes: sizes(files)?,
            files: vec![],
        };
        description.dimensions.insert(dimension.clone(), stored);
        let types = description.key_types(dimension)?;
        let stored = description.dimensions.get_mut(dimension);
        let stored = stored.expect("it was inserted");
        let files = files.iter().map(|rows| ends(rows, &stored.key, &types));
        stored.files = files.collect::<Result<_>>()?;
    }
    let sparse = match &dataset.strips {
        None => vec![],
        Some(new) => {
            let (strips, files) = strips::cut(new, dataset)?;
            description.strips = Some(strips);
            files
        }
    };
    check(&description)?;

    let put = async |directory: &Name, i: usize, rows: &RecordBatch, rows_in_a_group: usize| {
        let file = dataset.format.encode(rows, rows_in_a_group).await?;
        let name = format!("part-{i:05}.{}", dataset.format.extension());
        let at = url.prefix().clone().join(directory.as_ref()).join(name);
        store.put(&at, file.into()).await?;
        Ok::<_, StorageError>(())
    };
    for (frame, files) in &sparse {
        for (i, rows) in files.iter().enumerate() {
            put(frame, i, rows, SPARSE_ROWS_IN_A_GROUP).await?;
        }
    }
    for (dimension, files) in &dataset.files {
        let layout = description.layout(dimension);
        let mut first = 0;
        for (i, rows) in files.iter().enumerate() {
            let batch = numbered(&description, &layout, i, first, rows)?;
            first += rows.num_rows();
            put(dimension, i, &batch, ROWS_IN_A_GROUP).await?;
        }
    }
    let json = PutPayload::from(serde_json::to_vec_pretty(&description)?);
    match store.put_opts(&at, json, PutMode::Create.into()).await {
        Err(StoreError::AlreadyExists { .. }) => Err(StorageError::AlreadyExists(path.to_string())),
        written => Ok(written.map(|_| ())?),
    }
}

fn sizes(files: &[RecordBatch]) -> Result<BTreeMap<Name, u64>> {
    let mut sizes = BTreeMap::new();
    for rows in files {
        for (field, column) in rows.schema().fields().iter().zip(rows.columns()) {
            let size = column.to_data().get_slice_memory_size()?;
            *sizes.entry(field.name().as_str().into()).or_default() += size as u64;
        }
    }
    Ok(sizes)
}

/// The keys of the first and the last row of a file, if it has rows.
fn ends(
    rows: &RecordBatch,
    key: &[Name],
    types: &[HailType],
) -> Result<Option<[Vec<serde_json::Value>; 2]>> {
    let Some(last) = rows.num_rows().checked_sub(1) else {
        return Ok(None);
    };
    let key_of = |row: usize| {
        let fields = key.iter().zip(types).map(|(name, ty)| {
            let value = named(rows, name)?.slice(row, 1);
            Ok(to_json(&from_arrow(ty, value.as_ref())[0]))
        });
        fields.collect::<Result<_>>()
    };
    Ok(Some([key_of(0)?, key_of(last)?]))
}

fn check(description: &Description) -> Result<()> {
    description.format.check()?;
    for frame in description.frames.values() {
        for dimension in [&frame.top].into_iter().chain(&frame.nested) {
            if !description.dimensions.contains_key(dimension) {
                return Err(StorageError::NoCoordinates(dimension.clone()));
            }
        }
    }
    for dimension in description.dimensions.keys() {
        layout::validate(&description.layout(dimension))?;
    }
    if let Some(strips) = &description.strips {
        strips.check(description)?;
    }
    Ok(())
}

/// Whether two rows have the same key. It is an error if they are not sorted by it.
fn check_order(dimension: &Name, key: &[Name], files: &[RecordBatch]) -> Result<bool> {
    if key.is_empty() {
        return Ok(false);
    }
    // `NA` is last, as in Hail 2.
    let options = SortOptions {
        descending: false,
        nulls_first: false,
    };
    let mut ties = false;
    let mut last: Option<OwnedRow> = None;
    for rows in files {
        let columns = key.iter().map(|name| named(rows, name));
        let columns = columns.collect::<Result<Vec<_>>>()?;
        let sorted = columns
            .iter()
            .map(|column| SortField::new_with_options(column.data_type().clone(), options));
        let converter = RowConverter::new(sorted.collect())?;
        for row in &converter.convert_columns(&columns)? {
            if let Some(last) = &last {
                match last.row().cmp(&row) {
                    std::cmp::Ordering::Less => {}
                    std::cmp::Ordering::Equal => ties = true,
                    std::cmp::Ordering::Greater => {
                        return Err(StorageError::NotSorted(dimension.clone()));
                    }
                }
            }
            last = Some(row.owned());
        }
    }
    Ok(ties)
}

fn named(rows: &RecordBatch, name: &Name) -> Result<ArrayRef> {
    let column = rows.column_by_name(name);
    column
        .cloned()
        .ok_or_else(|| StorageError::MissingColumn(name.clone()))
}

/// The columns of file `i`, with the coordinates of its rows. Every list has to have an element for
/// each coordinate of the dimension it is along.
fn numbered(
    description: &Description,
    layout: &Layout,
    i: usize,
    first: usize,
    rows: &RecordBatch,
) -> Result<RecordBatch> {
    let coordinates = layout.top.iter().map(|(role, _)| -> ArrayRef {
        // A file has the rows of one strip.
        let of_row = |row: usize| if **role == *STRIP { i } else { first + row };
        let numbers = (0..rows.num_rows()).map(of_row);
        let numbers = numbers.map(|i| i64::try_from(i).expect("a row number"));
        Arc::new(Int64Array::from_iter_values(numbers))
    });
    let mut columns: Vec<ArrayRef> = coordinates.collect();
    for field in &layout.fields {
        let values = named(rows, &field.name)?;
        if let Some((over, _)) = field.nested.first() {
            let expected = description.dimensions[over].count;
            let wrong = |found: String| StorageError::WrongLength {
                field: field.name.clone(),
                found,
                over: over.clone(),
                expected,
            };
            let lists = values.as_list_opt::<i32>();
            let lists = lists.ok_or_else(|| wrong(format!("a {}", values.data_type())))?;
            if lists.null_count() > 0 {
                return Err(wrong("no list".to_string()));
            }
            let mut lengths = lists.offsets().lengths();
            if let Some(length) = lengths.find(|length| *length != expected) {
                return Err(wrong(format!("a list of {length}")));
            }
        }
        columns.push(values);
    }
    Ok(RecordBatch::try_new(schema(layout).into(), columns)?)
}

/// A dataset whose description was read.
#[derive(Clone, Debug)]
pub struct StoredDataset {
    source: SourceId,
    url: ListingTableUrl,
    description: Description,
    /// The ends of the files of each dimension.
    ends: BTreeMap<Name, Vec<Option<Ends>>>,
}

impl StoredDataset {
    pub async fn open(stores: &dyn Stores, path: &str) -> Result<StoredDataset> {
        let url = directory(path)?;
        let at = url.prefix().clone().join(DESCRIPTION);
        let found = match stores.store(&url)?.get(&at).await {
            Err(StoreError::NotFound { .. }) => {
                return Err(StorageError::NotFound(path.to_string()));
            }
            found => found?,
        };
        let description: Description = serde_json::from_slice(&found.bytes().await?)?;
        check(&description)?;
        let dimensions = description.dimensions.keys();
        let ends = dimensions.map(|name| Ok((name.clone(), description.ends(name)?)));
        let ends = ends.collect::<Result<_>>()?;
        let source = SourceId {
            path: url.as_str().into(),
            version: description.version.clone(),
        };
        Ok(StoredDataset {
            source,
            url,
            description,
            ends,
        })
    }

    pub fn frame(&self, name: &str) -> Result<Frame> {
        if let Some(sparse) = self.sparse_frame(name) {
            return sparse;
        }
        let stored = self.description.frames.get(name);
        let stored = stored.ok_or_else(|| StorageError::NoSuchFrame(name.into()))?;
        let dimensions = [&stored.top].into_iter().chain(&stored.nested);
        let roles = dimensions.map(|name| (name.clone(), self.dimension(name)));
        let fields = stored.fields.clone();
        Ok(Frame::read(&self.source, name, roles.collect(), fields)?)
    }

    /// What a plan calls the dataset.
    fn label(&self) -> &str {
        self.url.prefix().filename().unwrap_or("dataset")
    }

    /// The directory that has a frame, which is named by its rows unless the frame is sparse.
    fn directory<'a>(&'a self, frame: &'a Name) -> &'a Name {
        let stored = self.description.frames.get(frame);
        stored.map_or(frame, |stored| &stored.top)
    }

    pub fn col_key(&self) -> &[Name] {
        &self.description.col_key
    }

    fn dimension(&self, name: &Name) -> Dimension {
        let stored = &self.description.dimensions[name];
        let kind = DimensionKind::Discrete {
            key: match &stored.key[..] {
                [] => Key::None,
                key => Key::Fields(key.to_vec()),
            },
            ties: stored.ties,
        };
        Dimension::read(&self.source, name, kind)
    }

    /// The files of a dimension, as one table that is sorted by it.
    fn table(&self, dimension: &Name) -> Result<Arc<dyn TableProvider>, DataFusionError> {
        self.files(dimension, &self.description.layout(dimension), &[dimension])
    }

    /// The files of a directory, as one table with the columns of a layout that is sorted by some.
    fn files(
        &self,
        directory: &Name,
        layout: &Layout,
        sorted_by: &[&str],
    ) -> Result<Arc<dyn TableProvider>, DataFusionError> {
        let format = self.description.format;
        let reader = format.reader();
        let reader = reader.map_err(|error| DataFusionError::External(Box::new(error)))?;
        // The smallest and largest coordinate of each file show that files in order are sorted.
        let order = sorted_by.iter().map(|name| column(name).sort(true, false));
        let options = ListingOptions::new(reader)
            .with_file_extension(format!(".{}", format.extension()))
            .with_file_sort_order(vec![order.collect()]);
        let files = self.url.get_url().join(&format!("{directory}/"));
        let files = files.map_err(|error| DataFusionError::External(Box::new(error)))?;
        let config = ListingTableConfig::new(ListingTableUrl::try_new(files, None)?)
            .with_listing_options(options)
            .with_schema(schema(layout).into());
        Ok(Arc::new(ListingTable::try_new(config)?))
    }
}

/// The files of a dimension, read as ranges of its key. The rows can be given as lists.
#[derive(Debug)]
struct InRanges {
    /// All of them, in order.
    table: Arc<dyn TableProvider>,
    ends: Vec<Option<Ends>>,
    /// The whole key, with its types. The cuts are by its first fields.
    key: Vec<(Name, HailType)>,
    cuts: Cuts,
    lists: Option<InLists>,
}

/// Rows that are given as lists, one for each value of the first fields of their key.
#[derive(Clone, Debug)]
struct InLists {
    /// How many fields those are.
    by: usize,
    /// The columns, which are those of the files in the same order.
    schema: SchemaRef,
}

impl InRanges {
    /// Which files have rows in the range of each partition. A file that crosses a cut is in both.
    fn files(&self) -> Vec<Vec<usize>> {
        let cuts = &self.cuts.at;
        let is_in = |partition: usize, [first, last]: &Ends| {
            let from = partition.checked_sub(1).map(|cut| &cuts[cut]);
            let to = cuts.get(partition);
            from.is_none_or(|from| key_order(last, from).is_ge())
                && to.is_none_or(|to| key_order(first, to).is_lt())
        };
        let of = |partition: usize| {
            let ends = self.ends.iter().enumerate();
            let ends = ends.filter_map(|(i, ends)| Some((i, ends.as_ref()?)));
            let within = ends.filter(|(_, ends)| is_in(partition, ends));
            within.map(|(i, _)| i).collect()
        };
        (0..=cuts.len()).map(of).collect()
    }

    /// The scan of all files with those of each partition in its place.
    fn regrouped(&self, scan: &Arc<dyn ExecutionPlan>) -> DfResult<Arc<dyn ExecutionPlan>> {
        let source = scan.downcast_ref::<DataSourceExec>();
        let source = source.and_then(|scan| scan.data_source().downcast_ref::<FileScanConfig>());
        let Some(source) = source else {
            return internal_err!("the scan of a dimension is not of files");
        };
        // Vortex gives the pieces of a file as they are ready, unless the scan itself has an order. What is
        // above this one says that it has, so that would be a wrong answer.
        if source.output_ordering.is_empty() {
            return internal_err!("the scan of a dimension does not say its order");
        }
        let files = source.file_groups.iter().flat_map(FileGroup::iter);
        let mut files: Vec<&PartitionedFile> = files.collect();
        files.sort_by_key(|file| &file.object_meta.location);
        if files.len() != self.ends.len() {
            let (found, expected) = (files.len(), self.ends.len());
            return exec_err!("a dimension has {found} files, and was written with {expected}");
        }
        let group = |of: Vec<usize>| {
            let files = of.into_iter().map(|i| files[i].clone());
            FileGroup::new(files.collect())
        };
        let groups: Vec<_> = self.files().into_iter().map(group).collect();
        // DataFusion would divide large files evenly between the partitions, but for a scan that
        // declares what they are.
        let as_they_are = Partitioning::UnknownPartitioning(groups.len());
        let source = FileScanConfigBuilder::from(source.clone())
            .with_file_groups(groups)
            .with_output_partitioning(Some(as_they_are));
        Ok(DataSourceExec::from_data_source(source.build()))
    }
}

#[async_trait]
impl TableProvider for InRanges {
    fn schema(&self) -> SchemaRef {
        match &self.lists {
            Some(lists) => Arc::clone(&lists.schema),
            None => self.table.schema(),
        }
    }

    fn table_type(&self) -> TableType {
        self.table.table_type()
    }

    fn supports_filters_pushdown(
        &self,
        filters: &[&Expr],
    ) -> DfResult<Vec<TableProviderFilterPushDown>> {
        if self.lists.is_some() {
            return Ok(vec![
                TableProviderFilterPushDown::Unsupported;
                filters.len()
            ]);
        }
        self.table.supports_filters_pushdown(filters)
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&[usize]>,
        filters: &[Expr],
        _: Option<usize>,
    ) -> DfResult<Arc<dyn ExecutionPlan>> {
        let schema = self.schema();
        let every: Vec<usize> = (0..schema.fields().len()).collect();
        let asked = projection.unwrap_or(&every);
        // The fields that are cut by say where a partition ends, and those that lists are by where a list does,
        // whether or not anything else reads them. Without the column of a VDS, there would be fewer lists.
        let by = self.lists.as_ref().map_or(0, |lists| lists.by);
        let needed = by.max(self.cuts.by.len());
        let mut columns = asked.to_vec();
        let mut key = Vec::new();
        for (i, (name, _)) in self.key.iter().enumerate() {
            let column = schema.index_of(name)?;
            let place = columns.iter().position(|other| *other == column);
            if place.is_none() && i >= needed {
                break;
            }
            key.push(place.unwrap_or_else(|| {
                columns.push(column);
                columns.len() - 1
            }));
        }
        let scan = self
            .table
            .scan(state, Some(&columns), filters, None)
            .await?;
        let value = |((_, ty), value): (&(Name, HailType), &Value)| {
            let one = to_arrow(ty, std::slice::from_ref(value));
            ScalarValue::try_from_array(&one, 0)
        };
        let cuts = self.cuts.at.iter();
        let cuts = cuts.map(|cut| self.key.iter().zip(cut).map(value).collect());
        let cuts = cuts.collect::<DfResult<_>>()?;
        let of_lists = key[..by].to_vec();
        let ranges = RangesExec::try_new(self.regrouped(&scan)?, key, cuts)?;
        let rows: Arc<dyn ExecutionPlan> = match by {
            0 => Arc::new(ranges),
            _ => Arc::new(PackExec::try_new(
                Arc::new(ranges),
                of_lists,
                ENTRIES_IN_A_BATCH,
            )?),
        };
        if columns.len() == asked.len() {
            return Ok(rows);
        }
        let asked = (0..asked.len()).map(|i| {
            let name = rows.schema().field(i).name().clone();
            ProjectionExpr::new(Arc::new(Column::new(&name, i)), name)
        });
        let asked: Vec<_> = asked.collect();
        Ok(Arc::new(ProjectionExec::try_new(asked, rows)?))
    }
}

/// The datasets that an action reads.
#[derive(Clone, Debug, Default)]
pub struct Datasets(HashMap<SourceId, StoredDataset>);

impl Datasets {
    /// Open each dataset again. An action is of the version it was made from, so it is an error if
    /// there is another by now.
    pub async fn open(stores: &dyn Stores, sources: &BTreeSet<SourceId>) -> Result<Datasets> {
        let mut datasets = HashMap::new();
        for source in sources {
            let dataset = StoredDataset::open(stores, &source.path).await?;
            if dataset.source != *source {
                return Err(StorageError::Replaced(source.path.to_string()));
            }
            datasets.insert(source.clone(), dataset);
        }
        Ok(Datasets(datasets))
    }

    fn of<'a>(&'a self, dimension: &'a Dimension) -> (&'a StoredDataset, &'a Name) {
        let (source, name) = dimension
            .stored()
            .expect("only a stored dimension is known");
        (&self.0[source], name)
    }
}

impl Metadata for Datasets {
    fn coordinates(&self, dimension: &Dimension) -> usize {
        let (dataset, name) = self.of(dimension);
        dataset.description.dimensions[name].count
    }

    fn is_in_lists(&self, dimension: &Dimension) -> bool {
        let (dataset, name) = self.of(dimension);
        let mut frames = dataset.description.frames.values();
        frames.any(|frame| frame.nested.as_ref() == Some(name))
    }

    fn listing(&self, dimension: &Dimension) -> Frame {
        let (dataset, name) = self.of(dimension);
        let mut frames = dataset.description.frames.iter();
        let found = frames.find(|(_, frame)| frame.top == *name && frame.nested.is_none());
        let (frame, _) = found.expect("the rows and the columns of a dataset have a frame each");
        dataset.frame(frame).expect("it is stored")
    }

    fn bytes(&self, frame: &Frame, field: &Name) -> u64 {
        let FrameKind::Read { source, name, .. } = frame.kind() else {
            panic!("only a stored frame has a size")
        };
        let description = &self.0[source].description;
        let top = &description.frames[name].top;
        description.dimensions[top].bytes[field]
    }

    fn files(&self, dimension: &Dimension) -> Vec<Ends> {
        let (dataset, name) = self.of(dimension);
        dataset.ends[name].iter().flatten().cloned().collect()
    }

    fn strips(&self, frame: &Frame) -> Option<(Layout, usize)> {
        let (dataset, name) = self.stored(frame)?;
        let layout = dataset.strips_layout(dataset.directory(name))?;
        Some((layout, dataset.strips()?))
    }
}

impl Datasets {
    /// The stored dataset of a frame, and the name it has there.
    fn stored<'a>(&'a self, frame: &'a Frame) -> Option<(&'a StoredDataset, &'a Name)> {
        let FrameKind::Read { source, name, .. } = frame.kind() else {
            return None;
        };
        Some((&self.0[source], name))
    }

    fn scan_strips(&self, read: &ReadStrips) -> Result<LogicalPlan, DataFusionError> {
        let Some((dataset, name)) = self.stored(&read.frame) else {
            return exec_err!("only a stored frame is in strips");
        };
        let (_, table) = dataset.in_strips(dataset.directory(name), &read.cuts)?;
        let schema = table.schema();
        let coordinates = read.layout.coordinates().into_iter();
        let coordinates = coordinates.chain(read.layout.places());
        let mut columns: Vec<Name> = coordinates.map(|(name, _)| name).collect();
        let fields = read.layout.fields.iter();
        let fields = fields.filter(|field| field.stored == Stored::Column);
        let is_read = |name: &&Name| fields.clone().any(|field| field.name == **name);
        columns.extend(read.fields.iter().filter(is_read).cloned());
        let columns = columns.iter().map(|name| schema.index_of(name));
        let columns = columns.collect::<Result<Vec<_>, _>>()?;
        let name = format!("{}.{name}", dataset.label());
        LogicalPlanBuilder::scan(name, provider_as_source(table), Some(columns))?.build()
    }
}

impl Source for Datasets {
    fn length(&self, read: &ReadStrips) -> usize {
        let stored = self.stored(&read.frame);
        stored.map_or(1, |(dataset, name)| dataset.length(name))
    }

    fn scan(&self, frame: &Scheduled) -> Result<LogicalPlan, DataFusionError> {
        let (parts, cuts) = match frame.kind() {
            ScheduledKind::Read { parts, cuts } => (parts, cuts),
            ScheduledKind::Strips(read) => return self.scan_strips(read),
            _ => panic!("only a read is scanned"),
        };
        let not_stored = || {
            let form = format!("{frame} does not have the layout it is stored in");
            DataFusionError::NotImplemented(form)
        };
        // The frames that a read has are over the same rows, so they are in the same files.
        let [top] = frame.top() else {
            return Err(not_stored());
        };
        let (dataset, dimension) = self.of(&top.dimension);
        for part in parts {
            let FrameKind::Read { name, .. } = part.frame.kind() else {
                return Err(not_stored());
            };
            let stored = &dataset.description.frames[name];
            let nested = part.nested.iter().map(|(role, _)| role);
            let is_same = part.fields.is_empty() || nested.eq(&stored.nested);
            if stored.top != top.role || !is_same {
                return Err(not_stored());
            }
        }
        let table = dataset.table(dimension)?;
        let schema = table.schema();
        let fields = parts.iter().flat_map(|part| &part.fields);
        let columns = [&top.role].into_iter().chain(fields);
        let columns = columns.map(|name| schema.index_of(name));
        let columns = columns.collect::<Result<Vec<_>, _>>()?;
        let table = match cuts {
            None => table,
            Some(cuts) => {
                let types = dataset.description.key_types(dimension);
                let types = types.map_err(|error| DataFusionError::External(Box::new(error)))?;
                let key = dataset.description.dimensions[dimension].key.iter();
                Arc::new(InRanges {
                    table,
                    ends: dataset.ends[dimension].clone(),
                    key: key.cloned().zip(types).collect(),
                    cuts: cuts.clone(),
                    lists: None,
                })
            }
        };
        let name = format!("{}.{dimension}", dataset.label());
        LogicalPlanBuilder::scan(name, provider_as_source(table), Some(columns))?.build()
    }
}
