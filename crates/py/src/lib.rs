//! The bridge from Python to `hail2` and `engine`. The Python package `hail` is its only caller.
//!
//! Every method is one call into Rust, so an error arises on the line that made it. A run gives up
//! Python's lock, and an interrupt cancels it.
//!
//! Not built yet: a run as a value, with its report; results that are not held in memory; calls as
//! Python values; the settings of a session other than its workers.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use arrow::array::{RecordBatch, RecordBatchIterator, RecordBatchReader};
use arrow::compute::cast;
use arrow::datatypes::{DataType, Schema};
use arrow::ffi_stream::RecordBatchStreamReader;
use arrow::pyarrow::PyArrowType;
use datafusion::prelude::SessionConfig;
use hail_core::expr::TypeError;
use hail_core::hail2::{self, Hail2Error};
use hail_core::schedule::ScheduleError;
use hail_core::types::{HailType, Name, Value};
use hail_exec::distributed::processes::Processes;
use hail_exec::engine::{Engine, EngineError, PlanError};
use hail_exec::lower::LowerError;
use hail_exec::storage::{NewDataset, StorageError, StoredFrame};
use pyo3::create_exception;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyFloat, PyInt, PyString};
use tokio::runtime::Runtime;

create_exception!(hail, HailError, PyException, "What Hail raises.");
create_exception!(
    hail,
    NotBuiltError,
    HailError,
    "The prototype does not do this yet."
);

fn hail_error(error: impl std::fmt::Display) -> PyErr {
    HailError::new_err(error.to_string())
}

fn not_built(form: impl std::fmt::Display) -> PyErr {
    NotBuiltError::new_err(form.to_string())
}

fn of_type(error: TypeError) -> PyErr {
    hail_error(error)
}

fn of_hail2(error: Hail2Error) -> PyErr {
    match error {
        Hail2Error::NotBuilt(_) => not_built(error),
        _ => hail_error(error),
    }
}

fn of_storage(error: StorageError) -> PyErr {
    hail_error(error)
}

fn of_engine(error: EngineError) -> PyErr {
    match error {
        EngineError::Plan(
            PlanError::Schedule(ScheduleError::NotBuilt { .. })
            | PlanError::Lower(LowerError::NotBuilt { .. }),
        ) => not_built(error),
        _ => hail_error(error),
    }
}

static RUNTIME: LazyLock<Runtime> =
    LazyLock::new(|| Runtime::new().expect("the threads of the engine can be started"));

/// The engine of this process, once something needs it.
static ENGINE: Mutex<Option<Arc<Engine>>> = Mutex::new(None);

fn started() -> MutexGuard<'static, Option<Arc<Engine>>> {
    ENGINE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An engine that runs in this process. Its settings can be changed with DataFusion's environment
/// variables, such as `DATAFUSION_EXECUTION_BATCH_SIZE`.
fn new_engine() -> PyResult<Engine> {
    Ok(Engine::new(SessionConfig::from_env().map_err(hail_error)?))
}

fn engine() -> PyResult<Arc<Engine>> {
    let mut started = started();
    let engine = match started.take() {
        Some(engine) => engine,
        None => Arc::new(new_engine()?),
    };
    Ok(Arc::clone(started.insert(engine)))
}

/// Start the engine. With workers, each is a process that `command` starts, and they exchange files
/// in `scratch`.
#[pyfunction]
fn start(workers: Option<usize>, command: Vec<String>, scratch: &str) -> PyResult<()> {
    let mut started = started();
    if started.is_some() {
        return Err(hail_error("Hail has already started, and can be stopped"));
    }
    let mut engine = new_engine()?;
    if let Some(workers) = workers {
        let mut command = command.into_iter();
        let (1.., Some(program)) = (workers, command.next()) else {
            return Err(hail_error("there has to be a worker, and a command"));
        };
        let processes = Processes::new(workers, program, command.collect());
        let engine_on = engine.with_workers(Arc::new(processes), scratch);
        engine = engine_on.map_err(of_storage)?;
    }
    *started = Some(Arc::new(engine));
    Ok(())
}

/// End the workers. What needs an engine after this starts a new one.
#[pyfunction]
fn stop() {
    started().take();
}

/// What a worker answers to a line that it reads.
#[pyfunction]
fn answer(py: Python<'_>, line: String) -> PyResult<String> {
    let engine = engine()?;
    wait(py, async move { engine.answer(&line).await })
}

/// Run something to its end, or until Python is interrupted.
fn wait<T, F>(py: Python<'_>, future: F) -> PyResult<T>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    const BETWEEN_CHECKS: Duration = Duration::from_millis(100);
    let mut task = RUNTIME.spawn(future);
    loop {
        let done = py.detach(|| {
            RUNTIME.block_on(async { tokio::time::timeout(BETWEEN_CHECKS, &mut task).await })
        });
        match done {
            Ok(finished) => return finished.map_err(hail_error),
            Err(_) => {
                if let Err(interrupt) = py.check_signals() {
                    task.abort();
                    return Err(interrupt);
                }
            }
        }
    }
}

/// An expression of Hail 2, with its type.
#[pyclass(frozen, from_py_object)]
#[derive(Clone, Debug)]
struct Expr(hail2::Expr);

#[pymethods]
impl Expr {
    /// A Python value.
    #[staticmethod]
    fn literal(value: &Bound<'_, PyAny>) -> PyResult<Expr> {
        // A bool is an int in Python, so it comes first.
        let (ty, value) = if let Ok(value) = value.cast::<PyBool>() {
            (HailType::Bool, Value::Bool(value.is_true()))
        } else if value.is_instance_of::<PyInt>() {
            match value.extract::<i32>() {
                Ok(small) => (HailType::Int32, Value::Int32(small)),
                Err(_) => (HailType::Int64, Value::Int64(value.extract()?)),
            }
        } else if value.is_instance_of::<PyFloat>() {
            (HailType::Float64, Value::Float64(value.extract()?))
        } else if value.is_instance_of::<PyString>() {
            let text: String = value.extract()?;
            (HailType::Str, Value::Str(text.into()))
        } else {
            let ty = value.get_type();
            return Err(not_built(format!(
                "a {ty} as an expression is not built yet"
            )));
        };
        hail2::Expr::literal(ty, value).map(Expr).map_err(of_type)
    }

    #[staticmethod]
    fn missing(ty: &str) -> PyResult<Expr> {
        let ty = ty.parse().map_err(hail_error)?;
        hail2::Expr::literal(ty, Value::NA)
            .map(Expr)
            .map_err(of_type)
    }

    #[staticmethod]
    fn apply(function: &str, args: Vec<Expr>) -> PyResult<Expr> {
        let args = args.into_iter().map(|arg| arg.0).collect();
        hail2::Expr::apply(function, args)
            .map(Expr)
            .map_err(of_type)
    }

    #[staticmethod]
    fn if_else(condition: Expr, then: Expr, otherwise: Expr) -> PyResult<Expr> {
        let chosen = hail2::Expr::if_else(condition.0, then.0, otherwise.0);
        chosen.map(Expr).map_err(of_type)
    }

    #[staticmethod]
    fn aggregate(aggregator: &str, args: Vec<Expr>) -> PyResult<Expr> {
        let args = args.into_iter().map(|arg| arg.0).collect();
        hail2::Expr::aggregate(aggregator, args)
            .map(Expr)
            .map_err(of_hail2)
    }

    /// Its aggregations, over the elements where the condition is true.
    fn filter(&self, condition: Expr) -> PyResult<Expr> {
        self.0.filter(&condition.0).map(Expr).map_err(of_hail2)
    }

    /// A field of a struct.
    fn get_field(&self, name: &str) -> PyResult<Expr> {
        self.0.get_field(name).map(Expr).map_err(of_type)
    }

    /// What the field is called, if it is one.
    #[getter]
    fn name(&self) -> Option<&str> {
        self.0.name().map(|name| &**name)
    }

    #[getter]
    fn dtype(&self) -> String {
        self.0.ty().to_string()
    }
}

#[pyclass(frozen)]
#[derive(Debug)]
struct MatrixTable(hail2::MatrixTable);

type Fields = Vec<(String, Expr)>;
type Annotate =
    fn(&hail2::MatrixTable, &[(Name, hail2::Expr)]) -> Result<hail2::MatrixTable, Hail2Error>;

fn named(fields: Fields) -> Vec<(Name, hail2::Expr)> {
    let fields = fields
        .into_iter()
        .map(|(name, value)| (name.into(), value.0));
    fields.collect()
}

fn strings(names: &[Name]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

impl MatrixTable {
    fn annotate(&self, fields: Fields, method: Annotate) -> PyResult<MatrixTable> {
        let annotated = method(&self.0, &named(fields));
        annotated.map(MatrixTable).map_err(of_hail2)
    }
}

#[pymethods]
impl MatrixTable {
    fn field(&self, name: &str) -> PyResult<Expr> {
        self.0.field(name).map(Expr).map_err(of_hail2)
    }

    #[getter]
    fn row_key(&self) -> Vec<String> {
        strings(self.0.row_key())
    }

    #[getter]
    fn col_key(&self) -> Vec<String> {
        strings(self.0.col_key())
    }

    fn annotate_rows(&self, fields: Fields) -> PyResult<MatrixTable> {
        self.annotate(fields, hail2::MatrixTable::annotate_rows)
    }

    fn annotate_cols(&self, fields: Fields) -> PyResult<MatrixTable> {
        self.annotate(fields, hail2::MatrixTable::annotate_cols)
    }

    fn annotate_entries(&self, fields: Fields) -> PyResult<MatrixTable> {
        self.annotate(fields, hail2::MatrixTable::annotate_entries)
    }

    fn filter_rows(&self, condition: Expr, keep: bool) -> PyResult<MatrixTable> {
        let filtered = self.0.filter_rows(&condition.0, keep);
        filtered.map(MatrixTable).map_err(of_hail2)
    }

    fn filter_cols(&self, condition: Expr, keep: bool) -> PyResult<MatrixTable> {
        let filtered = self.0.filter_cols(&condition.0, keep);
        filtered.map(MatrixTable).map_err(of_hail2)
    }

    fn key_cols_by(&self, key: Vec<String>) -> PyResult<MatrixTable> {
        let key: Vec<Name> = key.into_iter().map(Name::from).collect();
        self.0.key_cols_by(&key).map(MatrixTable).map_err(of_hail2)
    }

    fn group_rows_by(&self, key: Fields) -> PyResult<GroupedMatrixTable> {
        let grouped = self.0.group_rows_by(&named(key));
        grouped.map(GroupedMatrixTable).map_err(of_hail2)
    }

    fn rows(&self) -> Table {
        Table(self.0.rows())
    }

    fn cols(&self) -> PyResult<Table> {
        self.0.cols().map(Table).map_err(of_hail2)
    }
}

/// A matrix table whose rows are in groups.
#[pyclass(frozen)]
#[derive(Debug)]
struct GroupedMatrixTable(hail2::GroupedMatrixTable);

#[pymethods]
impl GroupedMatrixTable {
    fn aggregate(&self, fields: Fields) -> PyResult<MatrixTable> {
        let aggregated = self.0.aggregate(&named(fields));
        aggregated.map(MatrixTable).map_err(of_hail2)
    }
}

#[pyclass(frozen)]
#[derive(Debug)]
struct Table(hail2::Table);

#[pymethods]
impl Table {
    /// Whether there is a row that has this key, and its fields without those of the key.
    fn index(&self, key: Vec<Expr>) -> PyResult<(Expr, Fields)> {
        let key: Vec<hail2::Expr> = key.into_iter().map(|key| key.0).collect();
        let row = self.0.index(&key).map_err(of_hail2)?;
        let fields = row.fields.into_iter();
        let fields = fields.map(|(name, value)| (name.to_string(), Expr(value)));
        Ok((Expr(row.is_defined), fields.collect()))
    }

    /// The fields of every row, in order, as a `pyarrow.RecordBatchReader`.
    fn collect(&self, py: Python<'_>) -> PyResult<PyArrowType<Box<dyn RecordBatchReader + Send>>> {
        let action = self.0.collect();
        let engine = engine()?;
        let output = wait(py, async move { engine.collect(&action).await })?;
        let output = output.map_err(of_engine)?;
        if output
            .layout
            .fields
            .iter()
            .any(|field| has_call(&field.value))
        {
            return Err(not_built("a call as a Python value is not built yet"));
        }
        // The coordinates come first, and are not fields.
        let first = output.layout.coordinates().len();
        let schema = hail_core::layout::schema(&output.layout);
        let fields: Vec<_> = (first..schema.fields().len()).collect();
        let schema = schema.project(&fields).map_err(hail_error)?;
        let batches = output.batches.into_iter();
        let batches = batches.map(move |batch| batch.project(&fields));
        let reader = RecordBatchIterator::new(batches.collect::<Vec<_>>(), schema.into());
        Ok(PyArrowType(Box::new(reader)))
    }
}

fn has_call(ty: &HailType) -> bool {
    match ty {
        HailType::Call => true,
        HailType::Array(element) => has_call(element),
        HailType::Struct(fields) => fields.iter().any(|(_, ty)| has_call(ty)),
        _ => false,
    }
}

/// The frames of a matrix table. A table has only the first.
const FRAMES: [&str; 3] = ["rows", "cols", "entries"];

#[pyfunction]
fn read_matrix_table(py: Python<'_>, path: String) -> PyResult<MatrixTable> {
    let engine = engine()?;
    let stored = wait(py, async move { engine.open(&path).await })?;
    let stored = stored.map_err(of_storage)?;
    let frame = |name| stored.frame(name).map_err(of_storage);
    let [rows, cols, entries] = FRAMES.map(frame);
    let key = stored.col_key().to_vec();
    let mt = hail2::MatrixTable::new(rows?, cols?, entries?, key);
    mt.map(MatrixTable).map_err(of_hail2)
}

#[pyfunction]
fn read_table(py: Python<'_>, path: String) -> PyResult<Table> {
    let engine = engine()?;
    let stored = wait(py, {
        let path = path.clone();
        async move { engine.open(&path).await }
    })?;
    let stored = stored.map_err(of_storage)?;
    let [rows, _, entries] = FRAMES;
    if stored.frame(entries).is_ok() {
        return Err(hail_error(format!("there is a matrix table at {path}")));
    }
    let rows = stored.frame(rows).map_err(of_storage)?;
    Ok(Table(hail2::Table::new(rows)))
}

/// Write an Arrow table as a table. Each of its batches becomes a file.
#[pyfunction]
fn write_table(
    py: Python<'_>,
    path: String,
    rows: PyArrowType<RecordBatchStreamReader>,
    key: Vec<String>,
    calls: Vec<String>,
) -> PyResult<()> {
    let (fields, rows) = typed(rows.0, &calls)?;
    let dataset = NewDataset {
        frames: BTreeMap::from([(FRAMES[0].into(), stored("row", None, fields))]),
        keys: BTreeMap::from([("row".into(), names(key))]),
        col_key: vec![],
        files: BTreeMap::from([("row".into(), rows)]),
        strips: None,
    };
    let engine = engine()?;
    wait(py, async move { engine.write(&path, &dataset).await })?.map_err(of_storage)
}

fn stored(top: &str, nested: Option<&str>, fields: Vec<(Name, HailType)>) -> StoredFrame {
    StoredFrame {
        top: top.into(),
        nested: nested.map(Name::from),
        fields,
    }
}

fn names(names: Vec<String>) -> Vec<Name> {
    names.into_iter().map(Name::from).collect()
}

/// Write Arrow tables as a matrix table. The entries are columns of `rows`, each value a list with
/// an element for each column of the matrix. Each batch of `rows` becomes a file.
#[pyfunction]
#[expect(clippy::too_many_arguments, reason = "Python names them")]
fn write_matrix_table(
    py: Python<'_>,
    path: String,
    rows: PyArrowType<RecordBatchStreamReader>,
    cols: PyArrowType<RecordBatchStreamReader>,
    entries: Vec<String>,
    row_key: Vec<String>,
    col_key: Vec<String>,
    calls: Vec<String>,
) -> PyResult<()> {
    let (row_fields, rows) = typed(rows.0, &calls)?;
    let (col_fields, cols) = typed(cols.0, &calls)?;
    let is_entry = |name: &Name| entries.iter().any(|entry| **entry == **name);
    let (entry_fields, row_fields): (Vec<_>, Vec<_>) =
        row_fields.into_iter().partition(|(name, _)| is_entry(name));
    if entry_fields.len() < entries.len() {
        return Err(hail_error("an entry field is not a column of the rows"));
    }
    let entry_fields = entry_fields.into_iter().map(|(name, ty)| match ty {
        HailType::Array(element) => Ok((name, *element)),
        _ => Err(hail_error(format!("the entry field {name} is not a list"))),
    });
    let frames = [
        stored("row", None, row_fields),
        stored("col", None, col_fields),
        stored("row", Some("col"), entry_fields.collect::<PyResult<_>>()?),
    ];
    let dataset = NewDataset {
        frames: FRAMES.map(Name::from).into_iter().zip(frames).collect(),
        keys: BTreeMap::from([("row".into(), names(row_key))]),
        col_key: names(col_key),
        files: BTreeMap::from([("row".into(), rows), ("col".into(), cols)]),
        strips: None,
    };
    let engine = engine()?;
    wait(py, async move { engine.write(&path, &dataset).await })?.map_err(of_storage)
}

type Typed = (Vec<(Name, HailType)>, Vec<RecordBatch>);

/// The columns of an Arrow table with their Hail types, stored as those types are.
fn typed(table: RecordBatchStreamReader, calls: &[String]) -> PyResult<Typed> {
    let mut fields = Vec::new();
    for field in table.schema().fields() {
        let name = field.name();
        let ty = hail_type(field.data_type(), calls.contains(name));
        let ty = ty.ok_or_else(|| {
            hail_error(format!(
                "{name} has the type {}, which Hail does not",
                field.data_type()
            ))
        })?;
        fields.push((Name::from(&**name), ty));
    }
    let stored = fields
        .iter()
        .map(|(name, ty)| arrow::datatypes::Field::new(name.as_ref(), ty.arrow(), true));
    let schema = Arc::new(Schema::new(stored.collect::<Vec<_>>()));
    let batches = table.map(|batch| {
        let batch = batch?;
        let columns = batch.columns().iter().zip(schema.fields());
        let columns = columns.map(|(column, field)| cast(column, field.data_type()));
        RecordBatch::try_new(Arc::clone(&schema), columns.collect::<Result<_, _>>()?)
    });
    let batches = batches.collect::<Result<_, _>>().map_err(hail_error)?;
    Ok((fields, batches))
}

/// The type of what a column holds. Its integers can be calls, which Arrow does not know about.
fn hail_type(ty: &DataType, calls: bool) -> Option<HailType> {
    Some(match ty {
        DataType::Int32 if calls => HailType::Call,
        DataType::List(element) | DataType::LargeList(element) => {
            HailType::array(hail_type(element.data_type(), calls)?)
        }
        _ if calls => return None,
        DataType::Boolean => HailType::Bool,
        DataType::Int32 => HailType::Int32,
        DataType::Int64 => HailType::Int64,
        DataType::Float32 => HailType::Float32,
        DataType::Float64 => HailType::Float64,
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => HailType::Str,
        DataType::Struct(fields) => {
            let fields = fields.iter().map(|field| {
                Some((
                    Name::from(&**field.name()),
                    hail_type(field.data_type(), false)?,
                ))
            });
            HailType::Struct(fields.collect::<Option<_>>()?)
        }
        _ => return None,
    })
}

#[pymodule]
fn _bridge(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    module.add("HailError", py.get_type::<HailError>())?;
    module.add("NotBuiltError", py.get_type::<NotBuiltError>())?;
    module.add_class::<Expr>()?;
    module.add_class::<MatrixTable>()?;
    module.add_class::<GroupedMatrixTable>()?;
    module.add_class::<Table>()?;
    module.add_function(wrap_pyfunction!(start, module)?)?;
    module.add_function(wrap_pyfunction!(stop, module)?)?;
    module.add_function(wrap_pyfunction!(answer, module)?)?;
    module.add_function(wrap_pyfunction!(read_matrix_table, module)?)?;
    module.add_function(wrap_pyfunction!(write_matrix_table, module)?)?;
    module.add_function(wrap_pyfunction!(read_table, module)?)?;
    module.add_function(wrap_pyfunction!(write_table, module)?)?;
    Ok(())
}
