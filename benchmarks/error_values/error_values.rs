//! What DataFusion does with each way to store a failure, and what it costs to look for one.
//!
//! `error_values facts` runs each operator on each form. `error_values bench` times the checks.

use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use arrow::array::{
    Array, ArrayRef, ArrowPrimitiveType, AsArray, BooleanArray, Int32Array, Int64Array,
    PrimitiveArray, RecordBatch, StringArray, StructArray, UnionArray,
};
use arrow::buffer::{BooleanBuffer, NullBuffer, ScalarBuffer};
use arrow::compute::kernels::numeric::{add, add_wrapping, mul, mul_wrapping};
use arrow::datatypes::{DataType, Field, Int32Type, Schema, UnionFields};
use datafusion::common::{DataFusionError, JoinType, Result, ScalarValue};
use datafusion::datasource::MemTable;
use datafusion::functions_aggregate::expr_fn::{array_agg, bool_or, count, first_value, min, sum};
use datafusion::logical_expr::{
    ColumnarValue, Partitioning, Volatility, col, create_udf, lit, when,
};
use datafusion::physical_plan::displayable;
use datafusion::prelude::{DataFrame, SessionConfig, SessionContext};

const ROWS: usize = 24_576_000;
/// The entries in a batch of the prototype.
const BATCH: usize = 128_000;
const ROUNDS: usize = 9;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("facts") => facts().await,
        Some("bench") => bench().await,
        _ => {
            eprintln!("usage: error_values facts|bench");
            std::process::exit(2)
        }
    }
}

// What works

/// Ten rows, of which row 3 failed.
fn forms() -> Vec<(&'static str, ArrayRef)> {
    let value: ArrayRef = Arc::new(Int64Array::from_iter(
        (0..10).map(|i| (i != 3).then_some(i % 4)),
    ));
    let error: ArrayRef = Arc::new(StringArray::from_iter(
        (0..10).map(|i| (i == 3).then_some("1 // 0")),
    ));
    let field = |name: &str, array: &ArrayRef| Field::new(name, array.data_type().clone(), true);
    let structs = StructArray::from(vec![
        (Arc::new(field("value", &value)), Arc::clone(&value)),
        (Arc::new(field("error", &error)), Arc::clone(&error)),
    ]);
    let union = UnionArray::try_new(
        UnionFields::try_new([0, 1], [field("value", &value), field("error", &error)])
            .expect("two fields"),
        ScalarBuffer::from_iter((0..10).map(|i| i8::from(i == 3))),
        None,
        vec![Arc::clone(&value), Arc::clone(&error)],
    )
    .expect("a union");
    vec![
        ("value", value),
        ("error", error),
        ("struct", Arc::new(structs)),
        ("union", Arc::new(union)),
    ]
}

async fn facts() -> Result<()> {
    let directory = std::env::temp_dir().join("hail-error-values");
    std::fs::create_dir_all(&directory)?;
    // Each takes `t` and a copy of it whose columns are `uid` and `uf`.
    type Operator = fn(DataFrame, DataFrame) -> Result<DataFrame>;
    let operators: [(&str, Operator); 13] = [
        ("filter on another column", |t, _| {
            t.filter(col("id").gt(lit(2)))
        }),
        ("conditional", |t, _| {
            t.select(vec![when(col("id").gt(lit(2)), col("f")).end()?])
        }),
        ("sort by another column", |t, _| {
            t.sort(vec![col("id").sort(false, false)])
        }),
        ("sort by it", |t, _| {
            t.sort(vec![col("f").sort(true, false)])
        }),
        ("carried through a hash join", |t, u| {
            t.join(u, JoinType::Inner, &["id"], &["uid"], None)
        }),
        ("join key", |t, u| {
            t.join(u, JoinType::Inner, &["f"], &["uf"], None)
        }),
        ("group key", |t, _| {
            t.aggregate(vec![col("f")], vec![count(col("id"))])
        }),
        ("min", |t, _| t.aggregate(vec![], vec![min(col("f"))])),
        ("min of each group", |t, _| {
            t.aggregate(vec![col("id") % lit(2)], vec![min(col("f"))])
        }),
        ("first_value of each group", |t, _| {
            let first = first_value(col("f"), vec![col("id").sort(true, false)]);
            t.aggregate(vec![col("id") % lit(2)], vec![first])
        }),
        ("array_agg", |t, _| {
            t.aggregate(vec![], vec![array_agg(col("f"))])
        }),
        ("is null", |t, _| t.filter(col("f").is_null())),
        ("shuffle by another column", |t, _| {
            t.repartition(Partitioning::Hash(vec![col("id")], 4))
        }),
    ];
    let forms = forms();
    print!("{:28}", "");
    for (name, _) in &forms {
        print!("{name:8}");
    }
    println!();
    let mut reasons = Vec::new();
    for (i, (operator, run)) in operators
        .into_iter()
        .map(|(name, run)| (name, Some(run)))
        .chain([("write Parquet and read it", None)])
        .enumerate()
    {
        print!("{operator:28}");
        for (form, array) in &forms {
            let config = SessionConfig::new()
                .with_target_partitions(4)
                .with_batch_size(2);
            let context = SessionContext::new_with_config(config);
            let table = |id: &str, f: &str| -> Result<DataFrame> {
                let schema = Arc::new(Schema::new(vec![
                    Field::new(id, DataType::Int64, false),
                    Field::new(f, array.data_type().clone(), true),
                ]));
                let ids: ArrayRef = Arc::new(Int64Array::from_iter_values(0..10));
                let batch =
                    RecordBatch::try_new(Arc::clone(&schema), vec![ids, Arc::clone(array)])?;
                let parts = vec![vec![batch.slice(0, 5)], vec![batch.slice(5, 5)]];
                context.read_table(Arc::new(MemTable::try_new(schema, parts)?))
            };
            let (t, u) = (table("id", "f")?, table("uid", "uf")?);
            let path = directory.join(format!("{form}{i}.parquet"));
            // A kernel may also panic.
            let run = tokio::spawn(async move {
                if let Some(run) = run {
                    return run(t, u)?.collect().await;
                }
                let path = path.to_string_lossy();
                t.write_parquet(&path, Default::default(), None).await?;
                context
                    .read_parquet(path.as_ref(), Default::default())
                    .await?
                    .collect()
                    .await
            });
            let result = match run.await {
                Ok(Ok(_)) => "yes",
                Ok(Err(error)) => {
                    reasons.push(format!(
                        "{operator}, {form}: {}",
                        first_line(&error.to_string())
                    ));
                    "no"
                }
                Err(_) => "panics",
            };
            print!("{result:8}");
        }
        println!();
    }
    std::fs::remove_dir_all(&directory)?;
    println!("\n{}\n", reasons.join("\n"));
    division_after_a_filter().await?;
    pruning().await
}

fn first_line(text: &str) -> &str {
    let line = text.lines().next().unwrap_or_default();
    &line[..line.len().min(160)]
}

/// Whether a division that SQL has after the filter can fail on a row that the filter drops.
async fn division_after_a_filter() -> Result<()> {
    let config = SessionConfig::new().with_target_partitions(1);
    let context = SessionContext::new_with_config(config);
    let column = |f: fn(i32) -> i32| Arc::new(Int32Array::from_iter_values((0..10).map(f))) as _;
    let batch = RecordBatch::try_from_iter([
        ("x", column(|i| i)),
        ("y", column(|i| i % 3)),
        ("z", column(|i| -i)),
        ("w", column(|i| i)),
    ])?;
    type Query = fn(DataFrame) -> Result<DataFrame>;
    let queries: [(&str, Query); 5] = [
        ("filter y <> 0, then x / y", |t| {
            t.filter(col("y").not_eq(lit(0)))?
                .select(vec![col("x") / col("y")])
        }),
        ("filter y <> 0, then y and x / y", |t| {
            t.filter(col("y").not_eq(lit(0)))?
                .select(vec![col("y"), col("x") / col("y")])
        }),
        ("filter y <> 0, then y and x / y + z", |t| {
            let sum = col("x") / col("y") + col("z");
            t.filter(col("y").not_eq(lit(0)))?
                .select(vec![col("y"), sum])
        }),
        ("filter y <> 0 and x / y > 1", |t| {
            t.filter(
                col("y")
                    .not_eq(lit(0))
                    .and((col("x") / col("y")).gt(lit(1))),
            )
        }),
        ("filter y <> 0, then filter x / y > 1", |t| {
            t.filter(col("y").not_eq(lit(0)))?
                .filter((col("x") / col("y")).gt(lit(1)))
        }),
    ];
    for (name, query) in queries {
        let query = query(context.read_batch(batch.clone())?)?;
        let plan = query.clone().create_physical_plan().await?;
        let result = query.collect().await;
        let result = result
            .map(|_| "runs".into())
            .unwrap_or_else(|e| e.to_string());
        println!("{name}: {}", first_line(&result));
        for line in displayable(plan.as_ref()).indent(false).to_string().lines() {
            println!("    {line}");
        }
    }
    Ok(())
}

/// Whether the terms of a filter that cannot fail still prune a Parquet file.
async fn pruning() -> Result<()> {
    let path = std::env::temp_dir().join("hail-error-values-pruning.parquet");
    let path = path.to_string_lossy();
    let context = SessionContext::new();
    let column = |f: fn(i32) -> i32| Arc::new(Int32Array::from_iter_values((0..9999).map(f))) as _;
    let batch = RecordBatch::try_from_iter([("x", column(|i| i)), ("y", column(|i| i % 7))])?;
    let all = context.read_batch(batch)?;
    all.write_parquet(&path, Default::default(), None).await?;
    let quotient = when(col("y").not_eq(lit(0)), col("x") / col("y")).end()?;
    let query = context
        .read_parquet(path.as_ref(), Default::default())
        .await?
        .filter(
            col("x")
                .gt(lit(500))
                .and(quotient.gt(lit(3)).or(col("y").eq(lit(0)))),
        )?;
    let plan = query.create_physical_plan().await?;
    println!("\n{}", displayable(plan.as_ref()).indent(false));
    std::fs::remove_dir_all(path.as_ref()).or_else(|_| std::fs::remove_file(path.as_ref()))?;
    Ok(())
}

// What it costs

/// Where `op` overflows, as one bit for each value, or `None` if it does not in the whole batch.
fn overflows<T: ArrowPrimitiveType>(
    a: &PrimitiveArray<T>,
    b: &PrimitiveArray<T>,
    op: impl Fn(T::Native, T::Native) -> bool + Copy,
) -> Option<BooleanArray> {
    let (x, y) = (a.values(), b.values());
    // A value under an `NA` can only be a false alarm here.
    let any = x
        .chunks(1024)
        .zip(y.chunks(1024))
        .any(|(x, y)| x.iter().zip(y).fold(false, |any, (&x, &y)| any | op(x, y)));
    if !any {
        return None;
    }
    let failed = BooleanBuffer::collect_bool(x.len(), |i| op(x[i], y[i]));
    let known = NullBuffer::union(a.nulls(), b.nulls());
    let failed = match &known {
        Some(known) => &failed & known.inner(),
        None => failed,
    };
    Some(BooleanArray::new(failed, None))
}

fn add_overflows(x: i32, y: i32) -> bool {
    let sum = x.wrapping_add(y);
    ((x ^ sum) & (y ^ sum)) < 0
}

fn mul_overflows(x: i32, y: i32) -> bool {
    let product = i64::from(x) * i64::from(y);
    product != i64::from(product as i32)
}

/// The median time of a pass over `ROWS` values, in nanoseconds for each value.
fn time<T>(name: &str, mut pass: impl FnMut() -> T) {
    let mut times: Vec<f64> = (0..ROUNDS)
        .map(|_| {
            let start = Instant::now();
            black_box(pass());
            start.elapsed().as_secs_f64()
        })
        .collect();
    times.sort_by(f64::total_cmp);
    println!("{name:58}{:6.3} ns", times[ROUNDS / 2] * 1e9 / ROWS as f64);
}

async fn bench() -> Result<()> {
    let batches = ROWS / BATCH;
    let column = |step: i64, size: i64| -> Vec<Int32Array> {
        (0..batches)
            .map(|batch| {
                let first = (batch * BATCH) as i64;
                let values = first..first + BATCH as i64;
                Int32Array::from_iter_values(values.map(|i| (i * step % size) as i32))
            })
            .collect()
    };
    let (xs, ys) = (column(7919, 100), column(104_729, 60));
    let twos = Int32Array::from_value(2, BATCH);
    let pairs = || xs.iter().zip(&ys);

    println!("x * 2 + y on int32");
    time("  wraps", || {
        for (x, y) in pairs() {
            black_box(add_wrapping(&mul_wrapping(x, &twos).expect("int32"), y).expect("int32"));
        }
    });
    time("  ends the query (Arrow's checked kernels)", || {
        for (x, y) in pairs() {
            black_box(add(&mul(x, &twos).expect("fits"), y).expect("fits"));
        }
    });
    time("  wraps, with a separate check for failures", || {
        for (x, y) in pairs() {
            let product = mul_wrapping(x, &twos).expect("int32");
            black_box(overflows(x, &twos, mul_overflows));
            black_box(overflows(
                product.as_primitive::<Int32Type>(),
                y,
                add_overflows,
            ));
            black_box(add_wrapping(&product, y).expect("int32"));
        }
    });

    let sometimes = Int32Array::from_iter_values((0..BATCH).map(|i| match i % 1000 {
        1 => i32::MAX,
        _ => 2,
    }));
    time("  the same, where one value in 1,000 fails", || {
        for (x, y) in pairs() {
            let product = mul_wrapping(x, &sometimes).expect("int32");
            black_box(overflows(x, &sometimes, mul_overflows));
            black_box(overflows(
                product.as_primitive::<Int32Type>(),
                y,
                add_overflows,
            ));
            black_box(add_wrapping(&product, y).expect("int32"));
        }
    });

    let large: Vec<Vec<i64>> = xs
        .iter()
        .map(|x| x.values().iter().map(|&x| i64::from(x) << 20).collect())
        .collect();
    println!("the sum of int64");
    time("  wraps", || {
        large
            .iter()
            .map(|x| x.iter().fold(0i64, |a, &b| a.wrapping_add(b)))
            .sum::<i64>()
    });
    time("  in 128 bits", || {
        large
            .iter()
            .map(|x| x.iter().fold(0i128, |a, &b| a + i128::from(b)))
            .sum::<i128>()
    });
    time("  in two halves, put together for each list", || {
        large.iter().map(|x| wide_sum(x)).sum::<i128>()
    });
    time("  checked at each step", || {
        large
            .iter()
            .map(|x| x.iter().try_fold(0i64, |a, &b| a.checked_add(b)))
            .sum::<Option<i64>>()
    });
    println!("the sum of int32");
    time("  into int64, which one list cannot overflow", || {
        xs.iter()
            .map(|x| x.values().iter().map(|&x| i64::from(x)).sum::<i64>())
            .sum::<i64>()
    });

    queries(&xs, &ys).await
}

/// The sum in 128 bits, from sums of the high and the low halves, which cannot overflow in a list.
fn wide_sum(values: &[i64]) -> i128 {
    let (high, low) = values.iter().fold((0i64, 0i64), |(high, low), &x| {
        (high + (x >> 32), low + (x & 0xffff_ffff))
    });
    (i128::from(high) << 32) + i128::from(low)
}

/// Whole queries, on one thread, where no value fails.
async fn queries(xs: &[Int32Array], ys: &[Int32Array]) -> Result<()> {
    let config = SessionConfig::new()
        .with_target_partitions(1)
        .with_batch_size(BATCH);
    let context = SessionContext::new_with_config(config);
    let check = |name: &str, adds: bool| {
        create_udf(
            name,
            vec![DataType::Int32, DataType::Int32],
            DataType::Boolean,
            Volatility::Immutable,
            Arc::new(move |args: &[ColumnarValue]| {
                let arrays = ColumnarValue::values_to_arrays(args)?;
                let (a, b) = (arrays[0].as_primitive(), arrays[1].as_primitive());
                let failed = match adds {
                    true => overflows::<Int32Type>(a, b, add_overflows),
                    false => overflows::<Int32Type>(a, b, mul_overflows),
                };
                // One value for the batch, which the operators above take without a loop.
                Ok(match failed {
                    None => ColumnarValue::Scalar(ScalarValue::Boolean(Some(false))),
                    Some(failed) => ColumnarValue::Array(Arc::new(failed)),
                })
            }),
        )
    };
    let (adds, multiplies) = (check("add_overflows", true), check("mul_overflows", false));
    let batches = xs
        .iter()
        .zip(ys)
        .map(|(x, y)| {
            let (x, y) = (
                Arc::new(x.clone()) as ArrayRef,
                Arc::new(y.clone()) as ArrayRef,
            );
            Ok(RecordBatch::try_from_iter([("x", x), ("y", y)])?)
        })
        .collect::<Result<Vec<_>>>()?;
    let table = Arc::new(MemTable::try_new(batches[0].schema(), vec![batches])?);

    let doubled = || col("x") * lit(2);
    let value = || doubled() + col("y");
    let failed = || {
        let product = multiplies.call(vec![col("x"), lit(2)]);
        product.or(adds.call(vec![doubled(), col("y")]))
    };
    let message = || when(failed(), lit("x * 2 + y overflows")).end();
    let t = || context.read_table(Arc::clone(&table) as _);
    let large = || value().gt(lit(128));
    for (name, query) in [
        (
            "aggregate: sum(x * 2 + y)",
            t()?.aggregate(vec![], vec![sum(value())])?,
        ),
        (
            "  and whether any failed",
            t()?.aggregate(vec![], vec![sum(value()), bool_or(failed())])?,
        ),
        (
            "  and the least message of those that failed",
            t()?.aggregate(vec![], vec![sum(value()), min(message()?)])?,
        ),
        (
            "aggregate in 100 groups: sum(x * 2 + y)",
            t()?.aggregate(vec![col("x")], vec![sum(value())])?,
        ),
        (
            "  and whether any failed",
            t()?.aggregate(vec![col("x")], vec![sum(value()), bool_or(failed())])?,
        ),
        (
            "  and the least message of those that failed",
            t()?.aggregate(vec![col("x")], vec![sum(value()), min(message()?)])?,
        ),
        (
            "filter: count where x * 2 + y > 128",
            t()?.filter(large())?
                .aggregate(vec![], vec![count(col("x"))])?,
        ),
        (
            "  keeping what failed, and looking for it above",
            t()?.filter(large().or(failed()))?
                .aggregate(vec![], vec![count(col("x")), bool_or(failed())])?,
        ),
    ] {
        let plan = query.create_physical_plan().await?;
        let mut times = Vec::new();
        for _ in 0..ROUNDS {
            // A plan keeps its state, so each run has its own.
            let plan = Arc::clone(&plan).reset_state()?;
            let start = Instant::now();
            let result = datafusion::physical_plan::collect(plan, context.task_ctx()).await?;
            times.push(start.elapsed().as_secs_f64());
            if result.iter().all(|batch| batch.num_rows() == 0) {
                return Err(DataFusionError::Internal("no result".into()));
            }
        }
        times.sort_by(f64::total_cmp);
        println!("{name:58}{:6.3} ns", times[ROUNDS / 2] * 1e9 / ROWS as f64);
    }
    Ok(())
}
