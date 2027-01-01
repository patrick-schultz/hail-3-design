//! The hand-written plans, on calls and blocks that are rows, and on ones that are in lists.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::{AsArray, RecordBatch};
use arrow::datatypes::{DataType, Field, Float64Type, Int64Type, Schema, SchemaRef};
use async_trait::async_trait;
use datafusion::catalog::{Session, TableProvider};
use datafusion::common::{Column, JoinType, NullHandling, Result, ScalarValue, UnnestOptions};
use datafusion::config::TableParquetOptions;
use datafusion::datasource::listing::PartitionedFile;
use datafusion::datasource::object_store::ObjectStoreUrl;
use datafusion::datasource::physical_plan::{
    FileGroup, FileScanConfigBuilder, FileSource, ParquetSource,
};
use datafusion::datasource::provider_as_source;
use datafusion::datasource::source::DataSourceExec;
use datafusion::execution::SessionStateBuilder;
use datafusion::functions_aggregate::expr_fn::{array_agg, first_value};
use datafusion::functions_nested::expr_fn::{array_length, make_array};
use datafusion::logical_expr::{
    Expr, ExprFunctionExt, LogicalPlan, LogicalPlanBuilder, TableType, cast, col, lit,
};
use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use datafusion::physical_expr::expressions::Column as PhysicalColumn;
use datafusion::physical_expr::{LexOrdering, Partitioning, PhysicalSortExpr};
use datafusion::physical_optimizer::optimizer::PhysicalOptimizer;
use datafusion::physical_plan::ExecutionPlan;
use datafusion::physical_plan::display::DisplayableExecutionPlan;
use datafusion::physical_plan::projection::{ProjectionExec, ProjectionExpr};
use datafusion::prelude::{DataFrame, SessionConfig, SessionContext};
use hail_core::aggregators::{Aggregator, over, resolve, tile_of_first};
use hail_core::functions::lists::{element, searchsorted, shared, unshared, zip_map};
use hail_core::types::HailType;
use hail_exec::df_ext::{
    BufferLastMerge, ColumnsFirst, ENTRIES_IN_A_BATCH, MergeSorted, NumberParametersLast,
    OrderedUnion, PackExec, Planner, RangesExec, aggregate_udf, in_row_udf, register,
};
use tokio::runtime::Runtime;

use super::kernels::{Scatter, TileOfRows, at, covered};
use super::{ROWS, files, loops};

/// What the files are, so that `benchmarks/vortex` can run the same plans on others.
#[derive(Clone, Copy, Debug)]
pub struct Format {
    /// After the name of a directory.
    pub suffix: &'static str,
    pub source: fn(&SchemaRef) -> Arc<dyn FileSource>,
}

pub const PARQUET: Format = Format {
    suffix: "",
    source: |schema| {
        let mut parquet = TableParquetOptions::default();
        parquet.global.pushdown_filters = true;
        let source = ParquetSource::new(Arc::clone(schema)).with_table_parquet_options(parquet);
        Arc::new(source)
    },
};

/// The files of a frame, one for each strip, in ranges of strips. It is what the prototype's own scan
/// makes, for either placement.
#[derive(Debug)]
struct Strips {
    files: Vec<PathBuf>,
    schema: SchemaRef,
    /// The first strip of each partition but the first.
    cuts: Vec<usize>,
    /// Whether rows are given as lists.
    is_packed: bool,
    format: Format,
}

impl Strips {
    fn new(dir: &Path, name: &str, threads: usize, is_packed: bool, format: Format) -> Strips {
        // Files of any format are written from the ones of Parquet, and have their schema.
        let first = fs::File::open(&files(&dir.join(name))[0]).unwrap();
        let schema = ParquetRecordBatchReaderBuilder::try_new(first).unwrap();
        let schema = Arc::clone(schema.schema());
        let files = files(&dir.join(format!("{name}{}", format.suffix)));
        let parts = threads.min(files.len());
        let cuts = (1..parts).map(|i| i * files.len() / parts).collect();
        Strips {
            files,
            schema,
            cuts,
            is_packed,
            format,
        }
    }
}

#[async_trait]
impl TableProvider for Strips {
    fn schema(&self) -> SchemaRef {
        if !self.is_packed {
            return Arc::clone(&self.schema);
        }
        // After the strip and the sample.
        let fields = self.schema.fields().iter().enumerate();
        let fields = fields.map(|(i, field)| match i {
            0 | 1 => field.as_ref().clone(),
            _ => {
                let list = DataType::new_list(field.data_type().clone(), true);
                Field::new(field.name(), list, field.is_nullable())
            }
        });
        Arc::new(Schema::new(fields.collect::<Vec<_>>()))
    }

    fn table_type(&self) -> TableType {
        TableType::Base
    }

    async fn scan(
        &self,
        _: &dyn Session,
        projection: Option<&[usize]>,
        _: &[Expr],
        _: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let ends = [&[0], &self.cuts[..], &[self.files.len()]].concat();
        let groups = ends.windows(2).map(|ends| {
            let files = self.files[ends[0]..ends[1]].iter().map(|file| {
                let size = fs::metadata(file).unwrap().len();
                PartitionedFile::new(file.to_str().unwrap(), size)
            });
            FileGroup::new(files.collect())
        });
        let source = (self.format.source)(&self.schema);
        let url = ObjectStoreUrl::local_filesystem();
        let every: Vec<usize> = (0..self.schema.fields().len()).collect();
        let asked = projection.unwrap_or(&every);
        // The strip says where a partition ends, whether or not anything else reads it.
        let mut columns = asked.to_vec();
        if !columns.contains(&0) {
            columns.push(0);
        }
        // Without the sample, there would be fewer lists.
        if self.is_packed && !columns.contains(&1) {
            columns.push(1);
        }
        // Vortex gives the pieces of a file in any order unless it is told that the order matters.
        let sorted_by = self.schema.fields().iter().take(2).enumerate();
        let sorted_by = sorted_by.map(|(i, field)| {
            PhysicalSortExpr::new_default(Arc::new(PhysicalColumn::new(field.name(), i))).asc()
        });
        let scan = FileScanConfigBuilder::new(url, source)
            .with_file_groups(groups.collect())
            .with_output_ordering(LexOrdering::new(sorted_by).into_iter().collect())
            .with_output_partitioning(Some(Partitioning::UnknownPartitioning(ends.len() - 1)))
            .with_projection_indices(Some(columns.clone()))?
            .build();
        // In the order of the strip, and then of the next column: the sample or the row.
        let of = |column: usize| columns.iter().position(|other| *other == column);
        let key = [of(0), of(1)].into_iter().map_while(|place| place);
        let cuts = self.cuts.iter();
        let cuts = cuts.map(|cut| vec![ScalarValue::Int64(Some(*cut as i64))]);
        let scan = DataSourceExec::from_data_source(scan);
        let key: Vec<usize> = key.collect();
        let mut ranges: Arc<dyn ExecutionPlan> =
            Arc::new(RangesExec::try_new(scan, key.clone(), cuts.collect())?);
        if self.is_packed {
            ranges = Arc::new(PackExec::try_new(ranges, key, ENTRIES_IN_A_BATCH)?);
        }
        if columns.len() == asked.len() {
            return Ok(ranges);
        }
        let asked = (0..asked.len()).map(|i| {
            let name = ranges.schema().field(i).name().clone();
            ProjectionExpr::new(Arc::new(PhysicalColumn::new(&name, i)), name)
        });
        let asked: Vec<_> = asked.collect();
        Ok(Arc::new(ProjectionExec::try_new(asked, ranges)?))
    }
}

/// How the calls and the blocks are stored, and how the plan reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    Rows,
    Lists,
    /// Stored as rows, which the scan gives as lists.
    Packed,
    /// Stored as rows, which `array_agg` makes into lists.
    Grouped,
}

pub struct Bench {
    runtime: Runtime,
    dir: PathBuf,
    threads: usize,
    samples: usize,
    format: Format,
}

impl fmt::Debug for Bench {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bench({})", self.dir.display())
    }
}

fn function(name: &str, args: &[HailType]) -> Arc<dyn Aggregator> {
    resolve(name, args).unwrap()
}

/// `count() where w`, or `weight w`, over rows or over the lists of the rows.
fn count(weight: Expr, in_lists: bool) -> Expr {
    let count = function("count", &[]);
    let (name, count) = match in_lists {
        true => ("over(count)", over(count)),
        false => ("count", count),
    };
    aggregate_udf(name.into(), count, true).call(vec![weight])
}

/// A function of one field, for each row or for each element of the lists.
fn each(value: Expr, ty: DataType, in_lists: bool, body: impl Fn(Expr) -> Expr) -> Expr {
    match in_lists {
        true => zip_map(vec![value], body(element(0, &ty))),
        false => body(value),
    }
}

fn n_alt(call: Expr) -> Expr {
    let (function, _) = hail_core::functions::resolve("n_alt_alleles", &[HailType::Call]).unwrap();
    (function.build)(&[HailType::Call], vec![call])
}

/// A column whose name is not all small letters.
fn field(name: &str) -> Expr {
    Expr::Column(Column::from_name(name))
}

const COUNTS: [&str; 4] = ["n_singleton", "any", "over_20", "over_60"];

impl Bench {
    pub fn new(dir: &Path, threads: usize, format: Format) -> Bench {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(threads)
            .enable_all()
            .build()
            .unwrap();
        let of_col = fs::File::open(&files(&dir.join("rows/col"))[0]).unwrap();
        let of_col = ParquetRecordBatchReaderBuilder::try_new(of_col).unwrap();
        let samples = of_col.metadata().file_metadata().num_rows();
        Bench {
            runtime,
            dir: dir.canonicalize().unwrap(),
            threads,
            samples: samples as usize,
            format,
        }
    }

    pub fn names(&self) -> Vec<(&'static str, &'static str)> {
        let works = ["read V", "read Ref", "calls", "blocks", "dense"];
        let ways = ["rows", "lists", "rows as lists", "array_agg"];
        let every = works
            .into_iter()
            .flat_map(|work| ways.map(|how| (work, how)));
        let every = every.filter(|(work, how)| *how != "array_agg" || work.starts_with("read"));
        every.collect()
    }

    /// The settings of `Engine::new`.
    fn context(&self, batch_size: usize) -> SessionContext {
        let mut config = SessionConfig::new()
            .with_target_partitions(self.threads)
            .with_batch_size(batch_size);
        let options = config.options_mut();
        options.optimizer.enable_round_robin_repartition = false;
        options.optimizer.preserve_file_partitions = 1;
        options.optimizer.subset_repartition_threshold = 1;
        options.optimizer.prefer_hash_join = false;
        options.execution.enable_file_stream_work_stealing = false;
        let mut rules = PhysicalOptimizer::new().rules;
        rules.insert(0, Arc::new(NumberParametersLast));
        rules.insert(1, Arc::new(ColumnsFirst));
        rules.insert(
            2,
            Arc::new(MergeSorted {
                rows_in_a_batch: batch_size,
            }),
        );
        rules.push(Arc::new(BufferLastMerge));
        let state = SessionStateBuilder::new()
            .with_config(config)
            .with_default_features()
            .with_physical_optimizer_rules(rules)
            .with_query_planner(Arc::new(Planner))
            .build();
        let context = SessionContext::new_with_state(state);
        register(&context);
        context
    }

    fn scan(&self, form: Form, name: &str) -> LogicalPlanBuilder {
        let directory = if form == Form::Lists { "lists" } else { "rows" };
        let directory = self.dir.join(directory);
        let is_packed = form == Form::Packed;
        let table = Strips::new(&directory, name, self.threads, is_packed, self.format);
        let source = provider_as_source(Arc::new(table));
        LogicalPlanBuilder::scan(name, source, None).unwrap()
    }

    fn plan(&self, work: &str, how: &str) -> Result<LogicalPlan> {
        let form = match how {
            "lists" => Form::Lists,
            "rows as lists" => Form::Packed,
            "array_agg" => Form::Grouped,
            _ => Form::Rows,
        };
        match work {
            "read V" => self.read("calls", &["row", "LGT", "GQ"], form),
            "read Ref" => self.read("reference", &["genome lo", "genome hi", "GQ"], form),
            "calls" => self.calls(form),
            "blocks" => self.blocks(form),
            "dense" => self.dense(form),
            other => panic!("no work {other}"),
        }
    }

    /// Only the scan: how many rows it gives, with what the other plans read.
    fn read(&self, name: &str, fields: &[&str], form: Form) -> Result<LogicalPlan> {
        if form == Form::Grouped {
            let lists = fields
                .iter()
                .map(|name| array_agg(field(name)).alias(*name));
            let rows = self.scan(form, name);
            return rows
                .aggregate(vec![col("strip"), col("col")], lists)?
                .build();
        }
        let columns = ["strip", "col"].iter().chain(fields);
        let columns: Vec<Expr> = columns.map(|name| field(name)).collect();
        self.scan(form, name).project(columns)?.build()
    }

    /// ```text
    /// F  = γ[strip; ac = scatter(sum)(row − first, n_alt(LGT))](V)
    /// F1 = γ[col; count(ac[row − first] = 1), count(GQ ≥ k), …](V ⋈[strip] F)
    /// ```
    fn calls(&self, form: Form) -> Result<LogicalPlan> {
        let in_lists = form != Form::Rows;
        let wrap = |inner| if in_lists { over(inner) } else { inner };
        let ints = |ty: DataType| {
            move |value, body: &dyn Fn(Expr) -> Expr| each(value, ty.clone(), in_lists, body)
        };
        let first = || col("strip") * lit(ROWS as i64);
        let place = ints(DataType::Int64)(col("row"), &|row| row % lit(ROWS as i64));
        let alternate = ints(DataType::Int32)(field("LGT"), &n_alt);
        let scatter = aggregate_udf("scatter(sum)".into(), wrap(Scatter::of_sum()), false);
        let alleles = self
            .scan(form, "calls")
            .aggregate(
                vec![col("strip")],
                vec![scatter.call(vec![place, alternate]).alias("ac")],
            )?
            .project(vec![
                col("strip").alias("of"),
                shared(col("ac"), &DataType::Int64).alias("ac"),
            ])?;
        let found = at(col("ac"), col("row"), first());
        let at_least = |least: i32| {
            ints(DataType::Int32)(field("GQ"), &move |quality| quality.gt_eq(lit(least)))
        };
        let sent = vec![
            col("col"),
            ints(DataType::Int64)(found, &|count| count.eq(lit(1_i64))).alias(COUNTS[0]),
            at_least(0).alias(COUNTS[1]),
            at_least(20).alias(COUNTS[2]),
            at_least(60).alias(COUNTS[3]),
        ];
        let joined = self.scan(form, "calls").join(
            alleles.build()?,
            JoinType::Inner,
            (vec!["strip"], vec!["of"]),
            None,
        )?;
        let counts = COUNTS.map(|name| count(col(name), in_lists).alias(name));
        joined
            .project(sent)?
            .aggregate(vec![col("col")], counts)?
            .build()
    }

    /// `γ[col; count weight (hi − lo) where GQ ≥ k, …](Ref)`
    fn blocks(&self, form: Form) -> Result<LogicalPlan> {
        let in_lists = form != Form::Rows;
        let [lo, hi] = ["genome lo", "genome hi"].map(field);
        let counts = [0, 20, 60].into_iter().zip(&COUNTS[1..]);
        let counts = counts.map(|(least, name)| {
            let weight = covered(lo.clone(), hi.clone(), field("GQ"), lit(least));
            count(weight, in_lists).alias(*name)
        });
        self.scan(form, "reference")
            .aggregate(vec![col("col")], counts)?
            .build()
    }

    /// The plan that `lower` makes for dense calls, then the mean of each row.
    fn dense(&self, form: Form) -> Result<LogicalPlan> {
        let in_lists = form != Form::Rows;
        let ordered = |name: &str| {
            let list = array_agg(col(name)).order_by(vec![
                col("strip").sort(true, false),
                col("row").sort(true, false),
            ]);
            list.build().map(|list| list.alias(name))
        };
        let sites = self
            .scan(Form::Rows, "row")
            .aggregate(vec![col("strip")], vec![ordered("row")?, ordered("locus")?])?;
        let sites = sites.build()?;
        let length = || cast(array_length(col("row")), DataType::Int64);
        // Of no place, so that the tile is as long as the strip, whatever is sent to it.
        let list_or = |value: Expr| match in_lists {
            true => make_array(vec![value]),
            false => value,
        };
        let none = lit(ScalarValue::Int32(None));
        let of_sites = LogicalPlanBuilder::from(sites.clone()).project(vec![
            col("strip").alias("block"),
            list_or(lit(0_i64)).alias("from"),
            list_or(lit(0_i64)).alias("to"),
            list_or(none).alias("value"),
            length().alias("height"),
            lit(0_i64).alias("sample"),
            col("row"),
        ])?;
        let of_sites = of_sites.build()?;
        let row_type = of_sites.schema().field(6).data_type().clone();
        let branch = |name: &str, key: &str, ty: DataType, ends: [Expr; 2]| {
            let places = LogicalPlanBuilder::from(sites.clone()).project(vec![
                col("strip").alias("of"),
                shared(col(key), &ty).alias("places"),
                length().alias("height"),
            ])?;
            let [from, to] = ends.map(|end| searchsorted(vec![col("places")], vec![end]));
            let on = (vec!["strip"], vec!["of"]);
            let rows = self.scan(form, name);
            let joined = rows.join(places.build()?, JoinType::Inner, on, None)?;
            joined
                .project(vec![
                    col("strip").alias("block"),
                    from.alias("from"),
                    to.alias("to"),
                    field("DP").alias("value"),
                    col("height"),
                    col("col").alias("sample"),
                    lit(ScalarValue::try_new_null(&row_type)?).alias("row"),
                ])?
                .build()
        };
        let next = each(col("row"), DataType::Int64, in_lists, |row| {
            row + lit(1_i64)
        });
        let calls = branch("calls", "row", DataType::Int64, [col("row"), next])?;
        let ends = ["genome lo", "genome hi"].map(field);
        let blocks = branch("reference", "locus", DataType::Int32, ends)?;
        let union = OrderedUnion::try_new(vec![of_sites, calls, blocks], vec!["block".into()])?;

        let width = lit(self.samples as i64);
        let mut args = ["from", "to", "height", "sample", "value"]
            .map(col)
            .to_vec();
        args.insert(4, width);
        let tile = match in_lists {
            true => tile_of_first(&HailType::Int32).unwrap(),
            false => TileOfRows::of_first(&HailType::Int32),
        };
        let tile = aggregate_udf("tile(first)".into(), tile, false).call(args);
        let view = DataType::ListView(Arc::new(Field::new_list_field(DataType::Int32, true)));
        let views = DataType::List(Arc::new(Field::new_list_field(view, true)));
        let options = UnnestOptions::new().with_null_handling(NullHandling::Drop);
        let mean = function("mean", &[HailType::Int32]);
        let mean = in_row_udf("over(mean)".into(), over(mean), false);
        LogicalPlanBuilder::from(union.into_plan())
            .aggregate(
                vec![col("block")],
                vec![
                    first_value(col("row"), vec![]).alias("row"),
                    tile.alias("tile"),
                ],
            )?
            .project(vec![col("row"), cast(col("tile"), views).alias("tile")])?
            .unnest_columns_with_options(vec!["row".into(), "tile".into()], options)?
            .project(vec![
                col("row"),
                mean.call(vec![unshared(col("tile"))]).alias("mean"),
            ])?
            .build()
    }

    /// The elements of a list, on average.
    fn length(&self, name: &str) -> usize {
        let files = files(&self.dir.join("rows").join(name));
        let rows = files.iter().map(|file| {
            let file = fs::File::open(file).unwrap();
            let file = ParquetRecordBatchReaderBuilder::try_new(file).unwrap();
            file.metadata().file_metadata().num_rows() as usize
        });
        rows.sum::<usize>() / (files.len() * self.samples)
    }

    fn frame(&self, work: &str, how: &str) -> DataFrame {
        let batch_size = if how.ends_with("lists") {
            let length = match work {
                "calls" | "read V" => self.length("calls"),
                "blocks" | "read Ref" => self.length("reference"),
                _ => self.length("calls").max(self.length("reference")),
            };
            (ENTRIES_IN_A_BATCH / length.max(1)).clamp(1, 8192)
        } else {
            8192
        };
        let plan = self.plan(work, how).unwrap();
        DataFrame::new(self.context(batch_size).state(), plan)
    }

    pub fn run(&self, work: &str, how: &str) -> f64 {
        let frame = self.frame(work, how);
        if work.starts_with("read") {
            return self.runtime.block_on(async {
                let plan = frame.create_physical_plan().await.unwrap();
                let context = Arc::new(self.context(8192).task_ctx());
                let parts = (0..plan.properties().partitioning.partition_count()).map(|i| {
                    let stream = plan.execute(i, Arc::clone(&context)).unwrap();
                    tokio::spawn(async move {
                        use futures::StreamExt;
                        let rows = stream.map(|batch| batch.unwrap().num_rows());
                        rows.fold(0, async |all, rows| all + rows).await
                    })
                });
                let mut rows = 0;
                for part in parts.collect::<Vec<_>>() {
                    rows += part.await.unwrap();
                }
                rows as f64
            });
        }
        let batches = self.runtime.block_on(frame.collect()).unwrap();
        batches.iter().map(|batch| check(work, batch)).sum()
    }

    pub fn explain(&self, only: &str) {
        for (work, how) in self.names() {
            if work.contains(only) {
                let frame = self.frame(work, how);
                let plan = self.runtime.block_on(frame.create_physical_plan()).unwrap();
                let plan = DisplayableExecutionPlan::new(plan.as_ref());
                println!("{work}, {how}\n{}", plan.indent(false));
            }
        }
    }
}

fn check(work: &str, batch: &RecordBatch) -> f64 {
    if work == "dense" {
        let means = batch.column_by_name("mean").unwrap();
        return means.as_primitive::<Float64Type>().values().iter().sum();
    }
    let numbers = |name: &str, row: usize| -> i64 {
        let column = batch.column_by_name(name);
        column.map_or(0, |column| column.as_primitive::<Int64Type>().value(row))
    };
    let of_sample =
        |row: usize| loops::check(numbers("col", row), COUNTS.map(|name| numbers(name, row)));
    (0..batch.num_rows()).map(of_sample).sum()
}
