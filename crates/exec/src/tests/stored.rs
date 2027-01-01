//! Generated datasets, written to an object store in memory.

use std::collections::BTreeMap;
use std::sync::Arc;

use arrow::array::RecordBatch;
use datafusion::object_store::memory::InMemory;
use datafusion::prelude::SessionConfig;
use hail_core::frames::{DimensionKind, FieldType, Frame, Key, SourceId};
use hail_core::hail2::{MatrixTable, Table};
use hail_core::layout::{Coord, Layout, Level, Rows, Stored, StoredField};
use hail_core::testing::frames::Dataset;
use hail_core::testing::stored::materialize;
use hail_core::types::{HailType, Name};
use url::Url;

use crate::engine::Engine;
use crate::storage::{Format, NewDataset, StorageError, StoredDataset, StoredFrame};

/// What every dataset of the suites is stored as, unless a test is about one.
pub const FORMAT: Format = if cfg!(feature = "vortex") {
    Format::Vortex
} else {
    Format::Parquet
};
/// How the scan of a stored file is printed.
pub const SCAN: &str = if cfg!(feature = "vortex") {
    "file_type=vortex"
} else {
    "file_type=parquet"
};
/// What is printed before the filter of a scan.
pub const PREDICATE: &str = if cfg!(feature = "vortex") {
    "predicate: "
} else {
    "predicate="
};
pub const PATH: &str = "memory:///some where/mt";

pub fn engine(partitions: usize, batch_size: usize) -> Engine {
    engine_on(&Arc::new(InMemory::new()), partitions, batch_size)
}

pub fn engine_on(store: &Arc<InMemory>, partitions: usize, batch_size: usize) -> Engine {
    let config = SessionConfig::new()
        .with_target_partitions(partitions)
        .with_batch_size(batch_size);
    let url = Url::parse("memory:///").unwrap();
    // As large files are, these are divided between partitions wherever that is allowed.
    let mut config = config;
    config.options_mut().optimizer.repartition_file_min_size = 0;
    Engine::new(config).with_store(&url, Arc::<InMemory>::clone(store))
}

pub fn block_on<T>(future: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().build();
    runtime.unwrap().block_on(future)
}

pub fn fields(frame: &Frame) -> Vec<(Name, HailType)> {
    let fields = frame.fields().map(|(name, ty)| match ty {
        FieldType::Value(ty) => (name.clone(), ty.clone()),
        FieldType::Index(_) => panic!("{name} is an index field"),
    });
    fields.collect()
}

/// A stored frame of the dataset, with the columns that hold it and not its coordinates.
fn columns(
    dataset: &Dataset,
    stored: &str,
    frame: &Frame,
    top: &str,
    nested: Option<&str>,
) -> RecordBatch {
    let source = SourceId {
        path: "mt".into(),
        version: "1".into(),
    };
    let nested = nested.iter().map(|role| ((*role).into(), Level::Dense));
    let nested: Vec<_> = nested.collect();
    let field = |(name, value)| StoredField {
        name,
        value,
        nested: nested.clone(),
        fill: None,
        stored: Stored::Column,
    };
    let layout = Layout {
        top: vec![(top.into(), Coord::Position)],
        rows: Rows::Every,
        fields: fields(frame).into_iter().map(field).collect(),
    };
    let mut batch = materialize(&dataset.read(&source, &stored.into()), &layout);
    batch.remove_column(0);
    batch
}

/// The rows in this many files, of which the last can be short or empty.
fn split(rows: &RecordBatch, files: usize) -> Vec<RecordBatch> {
    let size = rows.num_rows().div_ceil(files).max(1);
    let file = |i: usize| {
        let start = (i * size).min(rows.num_rows());
        rows.slice(start, size.min(rows.num_rows() - start))
    };
    (0..files).map(file).collect()
}

/// The fields that a frame is sorted by.
fn key(frame: &Frame) -> Vec<Name> {
    let (_, dimension) = frame.only_role().unwrap();
    match dimension.kind() {
        DimensionKind::Discrete {
            key: Key::Fields(key),
            ..
        } => key.clone(),
        DimensionKind::Discrete { .. } | DimensionKind::Continuous { .. } => vec![],
    }
}

/// A frame of the dataset, as a table in this many files. Its frame is called `rows`.
pub fn new_table(dataset: &Dataset, stored: &str, table: &Frame, files: usize) -> NewDataset {
    let (top, _) = table.only_role().unwrap();
    let rows = columns(dataset, stored, table, top, None);
    let frame = StoredFrame {
        top: top.clone(),
        nested: None,
        fields: fields(table),
    };
    NewDataset {
        format: FORMAT,
        frames: [("rows".into(), frame)].into(),
        keys: [(top.clone(), key(table))].into(),
        col_key: vec![],
        files: [(top.clone(), split(&rows, files))].into(),
        strips: None,
    }
}

/// The dataset with its rows in this many files, and its columns in one.
pub fn new_dataset(dataset: &Dataset, files: usize) -> NewDataset {
    let rows = columns(dataset, "R", &dataset.rows, "row", None);
    let entries = columns(dataset, "E", &dataset.entries, "row", Some("col"));
    let cols = columns(dataset, "C", &dataset.cols, "col", None);
    let both = rows.columns().iter().chain(entries.columns()).cloned();
    let schemas = [rows.schema(), entries.schema()].map(|schema| schema.as_ref().clone());
    let schema = arrow::datatypes::Schema::try_merge(schemas).unwrap();
    let rows = RecordBatch::try_new(schema.into(), both.collect()).unwrap();

    let frame = |frame: &Frame, top: &str, nested: Option<&str>| StoredFrame {
        top: top.into(),
        nested: nested.map(Name::from),
        fields: fields(frame),
    };
    NewDataset {
        format: FORMAT,
        frames: BTreeMap::from([
            ("rows".into(), frame(&dataset.rows, "row", None)),
            ("cols".into(), frame(&dataset.cols, "col", None)),
            (
                "entries".into(),
                frame(&dataset.entries, "row", Some("col")),
            ),
        ]),
        keys: BTreeMap::from([("row".into(), key(&dataset.rows))]),
        col_key: vec![],
        files: BTreeMap::from([
            ("row".into(), split(&rows, files)),
            ("col".into(), vec![cols]),
        ]),
        strips: None,
    }
}

/// The dataset's table and sites, stored next to it.
pub async fn store_tables(
    engine: &Engine,
    dataset: &Dataset,
    files: usize,
) -> Result<[Table; 2], StorageError> {
    let mut tables = Vec::new();
    for (stored, table) in [("T", &dataset.table), ("S", &dataset.sites)] {
        let path = format!("memory:///some where/{stored}");
        let new = new_table(dataset, stored, table, files);
        engine.write(&path, &new).await?;
        tables.push(Table::new(engine.open(&path).await?.frame("rows")?));
    }
    Ok(tables.try_into().expect("there are two"))
}

pub async fn store(
    engine: &Engine,
    dataset: &Dataset,
    files: usize,
) -> Result<StoredDataset, StorageError> {
    engine.write(PATH, &new_dataset(dataset, files)).await?;
    engine.open(PATH).await
}

pub fn matrix_table(stored: &StoredDataset) -> MatrixTable {
    let [rows, cols, entries] = ["rows", "cols", "entries"].map(|name| stored.frame(name).unwrap());
    MatrixTable::new(rows, cols, entries, stored.col_key().to_vec()).unwrap()
}
