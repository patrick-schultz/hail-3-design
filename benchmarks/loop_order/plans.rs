//! The same work as hand-written plans, with the functions and aggregators of the prototype.
//!
//! ```text
//! exists = zip_map(DP >= 10)
//! full     S = γ[; each(mean)(DP), each(mean)(DP * DP)](σ[n > 0.93 N](π[n = over(count)(exists), ac = …](E)))
//! blocked  R = σ[n > 0.93 N](γ[row; sum(n), sum(ac)](π[row, n = over(count)(exists), ac = …](E)))
//!          S = γ[block; each(mean)(DP), each(mean)(DP * DP)](E ⋈[row] R)
//! ```

use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, RecordBatch};
use arrow::datatypes::{DataType, Float64Type};
use datafusion::common::{JoinType, Result};
use datafusion::datasource::{MemTable, provider_as_source};
use datafusion::execution::SessionStateBuilder;
use datafusion::functions_aggregate::expr_fn::sum;
use datafusion::logical_expr::{Expr, LogicalPlan, LogicalPlanBuilder, cast, col, ident, lit};
use datafusion::physical_optimizer::optimizer::PhysicalOptimizer;
use datafusion::physical_plan::displayable;
use datafusion::prelude::{DataFrame, SessionConfig, SessionContext};
use hail_core::aggregators::{each, over, resolve};
use hail_core::functions::lists::{element, zip_map};
use hail_core::types::HailType;
use hail_exec::df_ext::{NumberParametersLast, Planner, aggregate_udf, in_row_udf, register};
use tokio::runtime::Runtime;

use super::{CALLED, DEPTH, Entries, rows_in_a_batch};

pub struct Bench {
    runtime: Runtime,
    context: SessionContext,
    /// What each task reads.
    tables: Vec<Arc<MemTable>>,
    samples: usize,
    is_blocked: bool,
}

impl Bench {
    /// A task for every thread, each of which has all the entries.
    pub fn new(entries: &Entries, threads: usize, rows: usize) -> Bench {
        let batches = entries.in_batches_of(rows);
        let tasks = (0..threads).map(|thread| {
            let mut batches = batches.clone();
            let first = thread * batches.len() / threads;
            batches.rotate_left(first);
            vec![batches]
        });
        Bench::of(entries, rows, tasks.collect())
    }

    /// A plan of one thread, in which the rows are cut into parts.
    pub fn cut(entries: &Entries, parts: usize) -> Bench {
        let rows = rows_in_a_batch(entries.samples);
        let batches = entries.in_batches_of(rows);
        let ends = (0..=parts)
            .map(|part| part * batches.len() / parts)
            .collect::<Vec<_>>();
        let partitions = ends
            .windows(2)
            .map(|ends| batches[ends[0]..ends[1]].to_vec());
        Bench::of(entries, rows, vec![partitions.collect()])
    }

    /// Tasks that run at once, each with its partitions.
    fn of(entries: &Entries, rows: usize, tasks: Vec<Vec<Vec<RecordBatch>>>) -> Bench {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(tasks.len())
            .enable_all()
            .build()
            .unwrap();
        let mut config = SessionConfig::new()
            .with_target_partitions(tasks[0].len())
            .with_batch_size(rows);
        config
            .options_mut()
            .optimizer
            .enable_round_robin_repartition = false;
        let mut rules = PhysicalOptimizer::new().rules;
        rules.insert(0, Arc::new(NumberParametersLast));
        let state = SessionStateBuilder::new()
            .with_config(config)
            .with_default_features()
            .with_physical_optimizer_rules(rules)
            .with_query_planner(Arc::new(Planner))
            .build();
        let context = SessionContext::new_with_state(state);
        register(&context);
        let schema = entries.batches[0].schema();
        let tables = tasks
            .into_iter()
            .map(|parts| Arc::new(MemTable::try_new(Arc::clone(&schema), parts).unwrap()));
        Bench {
            runtime,
            context,
            tables: tables.collect(),
            samples: entries.samples,
            is_blocked: entries.width < entries.samples,
        }
    }

    fn plan(&self, table: &Arc<MemTable>, with_rows: bool) -> Result<LogicalPlan> {
        let int = || element(0, &DataType::Int32);
        let exists = || {
            let is_deep = int().gt_eq(lit(DEPTH));
            let is_deep = datafusion::functions::expr_fn::coalesce(vec![is_deep, lit(false)]);
            zip_map(vec![ident("DP")], is_deep).alias("exists")
        };
        let of_row = || {
            let sum = over(resolve("sum", &[HailType::Int32]).unwrap());
            let count = over(resolve("count", &[]).unwrap());
            let (n_alt, _) =
                hail_core::functions::resolve("n_alt_alleles", &[HailType::Call]).unwrap();
            let n_alt = zip_map(
                vec![ident("GT")],
                (n_alt.build)(&[HailType::Call], vec![int()]),
            );
            let ac = in_row_udf("over(sum)".into(), sum, true).call(vec![n_alt, col("exists")]);
            let n = in_row_udf("over(count)".into(), count, true).call(vec![col("exists")]);
            [ac.alias("ac"), n.alias("n")]
        };
        let is_kept = |ac: Expr, n: Expr| {
            let least = lit(CALLED * self.samples as f64);
            // Both are used, so that neither is dropped.
            cast(n, DataType::Float64)
                .gt(least)
                .and(ac.gt_eq(lit(0_i64)))
        };
        let scan =
            || LogicalPlanBuilder::scan("e", provider_as_source(Arc::clone(table) as _), None);
        let entries = scan()?;
        let kept = match (with_rows, self.is_blocked) {
            (false, _) => entries.project(vec![col("block"), ident("DP"), exists()])?,
            (true, false) => {
                let entries =
                    entries.project(vec![col("block"), ident("GT"), ident("DP"), exists()])?;
                let [ac, n] = of_row();
                entries
                    .project(vec![col("block"), ident("DP"), col("exists"), ac, n])?
                    .filter(is_kept(col("ac"), col("n")))?
            }
            (true, true) => {
                let rows = entries.project(vec![col("row"), ident("GT"), exists()])?;
                let [ac, n] = of_row();
                let rows = rows
                    .project(vec![col("row").alias("of"), ac, n])?
                    .aggregate(
                        vec![col("of")],
                        vec![sum(col("ac")).alias("ac"), sum(col("n")).alias("n")],
                    )?
                    .filter(is_kept(col("ac"), col("n")))?
                    .project(vec![col("of")])?
                    .build()?;
                let entries = scan()?.project(vec![col("block"), col("row"), ident("DP")])?;
                let entries =
                    entries.join(rows, JoinType::Inner, (vec!["row"], vec!["of"]), None)?;
                entries.project(vec![col("block"), ident("DP"), exists()])?
            }
        };
        let square = zip_map(vec![ident("DP")], int() * int()).alias("square");
        let sent = kept.project(vec![col("block"), ident("DP"), square, col("exists")])?;
        let mean = |value: &str| {
            let mean = each(resolve("mean", &[HailType::Int32]).unwrap());
            let mean = aggregate_udf("each(mean)".into(), mean, true);
            mean.call(vec![ident(value), col("exists")]).alias(value)
        };
        let by = if self.is_blocked {
            vec![col("block")]
        } else {
            vec![]
        };
        sent.aggregate(by, vec![mean("DP"), mean("square")])?
            .project(vec![ident("DP"), col("square")])?
            .build()
    }

    pub fn run(&self, with_rows: bool) -> f64 {
        let tasks = self.tables.iter().map(|table| {
            let plan = self.plan(table, with_rows).unwrap();
            let frame = DataFrame::new(self.context.state(), plan);
            self.runtime.spawn(frame.collect())
        });
        let tasks: Vec<_> = tasks.collect();
        let checks = tasks.into_iter().map(|task| {
            let batches = self.runtime.block_on(task).unwrap().unwrap();
            batches
                .iter()
                .flat_map(RecordBatch::columns)
                .map(total)
                .sum::<f64>()
        });
        checks.reduce(f64::max).unwrap() / self.samples as f64
    }

    /// The plan, as DataFusion runs it.
    pub fn explain(&self, with_rows: bool) -> String {
        let plan = self.plan(&self.tables[0], with_rows).unwrap();
        let frame = DataFrame::new(self.context.state(), plan);
        let plan = self.runtime.block_on(frame.create_physical_plan()).unwrap();
        displayable(plan.as_ref()).indent(false).to_string()
    }
}

/// The sum of the numbers in a column of lists.
fn total(column: &ArrayRef) -> f64 {
    let lists = column.as_list::<i32>();
    let ends = [0, lists.len()].map(|i| lists.value_offsets()[i] as usize);
    let values = lists.values().as_primitive::<Float64Type>();
    values.values()[ends[0]..ends[1]].iter().sum()
}
