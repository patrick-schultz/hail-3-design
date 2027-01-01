//! A Hail 2 pipeline over a stored dataset gives what Hail 2 defines, through every pass and
//! DataFusion.

use std::cell::Cell;

use datafusion::physical_plan::displayable;
use hail_core::expr::Expr;
use hail_core::frames::{DimensionKind, Key};
use hail_core::hail2::{Axis, MatrixTable, Table};
use hail_core::model::ModelField;
use hail_core::schedule::ScheduleError;
use hail_core::testing::Choices;
use hail_core::testing::frames::{Dataset, dataset, same, with_sites};
use hail_core::testing::generated;
use hail_core::testing::hail2::{
    Method, Named, Reference, annotate, field, keep, pipeline, tracer,
};
use hail_core::testing::stored::denote;
use hail_core::types::{HailType, Value};
use proptest::prelude::*;

use super::source::{five_by_four, prints_its_stored_plans};
use super::stored::{
    FORMAT, PREDICATE, SCAN, block_on, engine, matrix_table, new_table, store, store_tables,
};
use crate::engine::{Engine, EngineError, PlanError};
use crate::lower::{LowerError, Lowered};
use crate::storage::Format;

/// How many plans of an action have a node that prints like this. An aggregate of all rows prints as
/// one with a key does, so those are left out.
fn plans_with(lowered: &Lowered, node: &str) -> usize {
    let steps = lowered.materialized.iter().map(|(step, _)| step);
    let plans = steps.chain([&lowered.action]);
    let plans = plans.map(|step| step.plan.display_indent().to_string());
    plans
        .filter(|plan| plan.replace("groupBy=[[]]", "").contains(node))
        .count()
}

#[test]
fn a_pipeline_gives_what_hail_2_defines() {
    let (ran, not_built) = (Cell::new(0), Cell::new(0));
    let (joined, grouped) = (Cell::new(0), Cell::new(0));
    let programs = generated(500, |c| {
        let dataset = dataset(c);
        let methods = if c.one_in(20) {
            tracer(0.5, 0.6)
        } else {
            pipeline(c, &dataset)
        };
        (dataset, methods)
    });
    let config = ProptestConfig::with_cases(500);
    proptest!(config, |(
        (dataset, methods) in programs,
        files in 1..4_usize,
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
        max_small in prop::sample::select(vec![0, 0, 60, 1 << 20]),
    )| {
        let engine = engine(partitions, batch_size).with_max_small(max_small);
        let stored = block_on(store(&engine, &dataset, files)).unwrap();
        let tables = block_on(store_tables(&engine, &dataset, files)).unwrap();
        let call = |mt: MatrixTable, method: &Method| method.in_tables(&tables).call(&mt).unwrap();
        let mt = methods.iter().fold(matrix_table(&stored), call);
        let reference = methods.iter().fold(Reference::new(&dataset), |on, method| on.call(method));
        for (axis, table) in [(Axis::Rows, mt.rows()), (Axis::Cols, mt.cols().unwrap())] {
            let action = table.collect();
            let output = match block_on(engine.collect(&action)) {
                Err(EngineError::Plan(
                    PlanError::Schedule(ScheduleError::NotBuilt { .. })
                    | PlanError::Lower(LowerError::NotBuilt { .. }),
                )) => {
                    not_built.set(not_built.get() + 1);
                    continue;
                }
                output => output.map_err(|error| error.to_string()),
            };
            let found = output.and_then(|output| denote(&output.batches, &output.layout));
            let checked = found.and_then(|found| same(&reference.table(axis), &found));
            prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
            ran.set(ran.get() + 1);
            block_on(prints_its_stored_plans(&engine, &action)).map_err(TestCaseError::fail)?;
            let lowered = block_on(engine.lower(&action)).unwrap();
            joined.set(joined.get() + plans_with(&lowered, "Left Join"));
            grouped.set(grouped.get() + plans_with(&lowered, "groupBy=[["));
        }
    });
    let (ran, not_built) = (ran.get(), not_built.get());
    assert!(ran > 9 * not_built, "{ran} ran, and {not_built} did not");
    let (joined, grouped) = (joined.get(), grouped.get());
    assert!(joined > 20, "{joined} of {ran} joined");
    assert!(grouped > 20, "{grouped} of {ran} grouped");
}

#[test]
fn a_matrix_of_relatedness_is_what_hail_2_defines() {
    let (ran, not_built) = (Cell::new(0), Cell::new(0));
    let (no_rows, no_cols) = (Cell::new(0), Cell::new(0));
    let programs = generated(500, |c| {
        let dataset = dataset(c);
        let methods = pipeline(c, &dataset);
        (dataset, methods)
    });
    let config = ProptestConfig::with_cases(400);
    proptest!(config, |(
        (dataset, methods) in programs,
        files in 1..4_usize,
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
    )| {
        let reference = methods.iter().fold(Reference::new(&dataset), |on, method| on.call(method));
        let Some((call, expected)) = reference.relatedness() else {
            return Ok(());
        };
        let engine = engine(partitions, batch_size);
        let stored = block_on(store(&engine, &dataset, files)).unwrap();
        let tables = block_on(store_tables(&engine, &dataset, files)).unwrap();
        let on = |mt: MatrixTable, method: &Method| method.in_tables(&tables).call(&mt).unwrap();
        let mt = methods.iter().fold(matrix_table(&stored), on);
        let call = mt.field(&call).unwrap();
        let action = mt.genetic_relatedness_matrix(&call).unwrap().collect();
        let output = match block_on(engine.collect(&action)) {
            Err(EngineError::Plan(
                PlanError::Schedule(ScheduleError::NotBuilt { .. })
                | PlanError::Lower(LowerError::NotBuilt { .. }),
            )) => {
                not_built.set(not_built.get() + 1);
                return Ok(());
            }
            output => output.map_err(|error| error.to_string()),
        };
        let found = output.and_then(|output| denote(&output.batches, &output.layout));
        let checked = found.and_then(|found| same(&expected, &found));
        prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
        ran.set(ran.get() + 1);
        block_on(prints_its_stored_plans(&engine, &action)).map_err(TestCaseError::fail)?;
        let cols = expected.extents.values().next().copied().unwrap_or(0);
        no_cols.set(no_cols.get() + u32::from(cols == 0));
        let ModelField::Values(cells) = &expected.fields["x"] else {
            panic!("the cells are values")
        };
        // Nothing over nothing.
        let is_nan = |cell: &Value| matches!(cell, Value::Float64(cell) if cell.is_nan());
        no_rows.set(no_rows.get() + u32::from(cols > 0 && cells.iter().all(is_nan)));
    });
    let (ran, not_built) = (ran.get(), not_built.get());
    assert!(
        ran > 100 && ran > 9 * not_built,
        "{ran} ran, and {not_built} did not"
    );
    let (no_rows, no_cols) = (no_rows.get(), no_cols.get());
    assert!(no_rows > 10, "{no_rows} of {ran} have no rows");
    assert!(no_cols > 5, "{no_cols} of {ran} have no columns");
}

/// The entries that the two arguments of a dot read are one column, so half of the product is computed.
/// The partitions read and compute the rows, and one aggregate multiplies them.
#[test]
fn a_product_is_an_aggregate_with_one_column_twice() {
    let engine = engine(3, 2);
    let stored = block_on(store(&engine, &five_by_four(), 3)).unwrap();
    let mt = matrix_table(&stored);
    let action = mt.genetic_relatedness_matrix(&mt.field("GT").unwrap());
    let action = action.unwrap().collect();
    let plans = block_on(async {
        let lowered = engine.lower(&action).await.unwrap();
        engine.physical_plans(&lowered).await.unwrap()
    });
    let plan = plans.last().unwrap();
    let plan = displayable(plan.as_ref()).indent(false).to_string();
    assert_eq!(plan.matches("tile(dot)(z, z)").count(), 1, "{plan}");
    let operators = plan.lines().skip_while(|line| !line.contains("tile(dot)"));
    let operators = operators.map(|line| line.trim().split(':').next().unwrap());
    let found: Vec<&str> = operators.take(3).collect();
    let expected = ["AggregateExec", "InTasksExec", "ProjectionExec"];
    assert_eq!(found, expected, "{plan}");
    assert!(
        plan.contains("mode=Single, gby=[], aggr=[tile(dot)"),
        "{plan}"
    );
    assert_eq!(plan.matches(SCAN).count(), 1, "{plan}");
    for operator in ["Join", "Repartition", "SortExec"] {
        assert!(!plan.contains(operator), "{plan}");
    }
}

/// The entries are read once and at every column. The aggregates of fewer columns share one gather.
#[test]
fn aggregates_over_two_sets_of_columns_are_one_pass() {
    let engine = engine(3, 2);
    let stored = block_on(store(&engine, &five_by_four(), 3)).unwrap();
    let mean = |of: &str| Named::aggregate("mean", [field(of)], None);
    let deep = Expr::apply(">", [field("DP"), field("rid")]);
    let methods = [
        annotate(Axis::Rows, "all", mean("DP")),
        keep(Axis::Cols, field("is_case")),
        Method::Annotate(
            Axis::Rows,
            vec![
                ("cases".into(), mean("DP")),
                ("deep".into(), Named::aggregate("count", [], Some(deep))),
            ],
        ),
    ];
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = methods.iter().fold(matrix_table(&stored), call);
    let plans = block_on(async {
        let lowered = engine.lower(&mt.rows().collect()).await.unwrap();
        engine.physical_plans(&lowered).await.unwrap()
    });
    let plan = plans.last().unwrap();
    let plan = displayable(plan.as_ref()).indent(false).to_string();
    assert_eq!(plan.matches(SCAN).count(), 1, "{plan}");
    assert_eq!(plan.matches("take_places(").count(), 1, "{plan}");
    assert!(!plan.contains("Join"), "{plan}");
}

/// The columns by themselves are not wide, and entries are, though few of them are kept.
#[test]
fn a_plan_is_as_wide_as_the_lists_it_reads() {
    let engine = engine(3, 2);
    let stored = block_on(store(&engine, &five_by_four(), 3)).unwrap();
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = tracer(0.01, 0.95).iter().fold(matrix_table(&stored), call);
    let widths = |table: Table| {
        let lowered = block_on(engine.lower(&table.collect())).unwrap();
        let mut widths = lowered.materialized.iter().map(|(step, _)| step.width);
        (widths.by_ref().collect::<Vec<_>>(), lowered.action.width)
    };
    assert_eq!(widths(mt.rows()), (vec![1], 4));
    // The mean depths are computed first.
    assert_eq!(widths(mt.cols().unwrap()), (vec![1, 4], 1));
}

#[test]
fn the_tracer_reads_the_entries_once_and_joins_nothing() {
    let engine = engine(3, 2);
    let stored = block_on(store(&engine, &five_by_four(), 3)).unwrap();
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = tracer(0.01, 0.95).iter().fold(matrix_table(&stored), call);
    let plans = |table: Table| {
        let plans = block_on(async {
            let lowered = engine.lower(&table.collect()).await.unwrap();
            engine.physical_plans(&lowered).await.unwrap()
        });
        let printed = plans
            .iter()
            .map(|plan| displayable(plan.as_ref()).indent(false).to_string());
        printed.collect::<Vec<_>>().join("\n")
    };
    let (rows, cols) = (plans(mt.rows()), plans(mt.cols().unwrap()));
    for plan in [&rows, &cols] {
        // The columns, and the rows with their entries.
        let scans = plan.lines().filter(|line| line.contains(SCAN));
        let scans: Vec<&str> = scans.collect();
        assert_eq!(scans.len(), 2, "{plan}");
        assert!(
            !plan.contains("Join") && !plan.contains("Repartition"),
            "{plan}"
        );
        // The call rate is computed once, though the filter and the result both use it.
        assert_eq!(plan.matches("over(count)").count(), 1, "{plan}");
        assert_eq!(plan.matches("take_places(GT").count(), 1, "{plan}");
        // The filters on stored fields are part of the scans, and skip what they can by its range.
        assert!(scans[0].contains(&format!("{PREDICATE}pop")), "{plan}");
        assert!(scans[1].contains(&format!("{PREDICATE}AF")), "{plan}");
        if FORMAT == Format::Parquet {
            assert!(scans[1].contains("AF_max@0 > 0.01"), "{plan}");
        }
        assert!(!plan.contains("FilterExec: AF"), "{plan}");
    }
    // `mt.rows()` never reads the depths. Its rows stay in order.
    assert!(!rows.contains("DP"), "{rows}");
    let result = rows.split("\n\n").last().unwrap();
    // The merge reads one partition after another, and all of them run.
    let lines: Vec<&str> = result.lines().map(str::trim_start).collect();
    assert!(lines[1].starts_with("SortPreservingMergeExec"), "{result}");
    assert!(lines[2].starts_with("BufferExec"), "{result}");
    assert!(
        !result.contains("SortExec") && !result.contains("Coalesce"),
        "{result}"
    );
    // In `mt.cols()` the partial means are the only thing that partitions exchange.
    let result = cols.split("\n\n").nth(1).unwrap();
    assert_eq!(
        result.matches("CoalescePartitionsExec").count(),
        1,
        "{result}"
    );
}

/// A filter on what is found in a table is part of the scan, so the entries of a row that it drops are
/// not decoded.
#[test]
fn a_small_table_is_searched_and_not_joined() {
    let (engine, dataset) = (engine(3, 2), five_by_four());
    let stored = block_on(store(&engine, &dataset, 3)).unwrap();
    let [ht, _] = block_on(store_tables(&engine, &dataset, 1)).unwrap();
    let found = |key: &str, name: &str| Named::lookup(ht.clone(), field(key), name);
    let known = Expr::apply("is_defined", [field("score")]);
    let sized = Expr::apply("*", [field("DP"), field("size")]);
    let methods = [
        annotate(Axis::Rows, "score", found("gene", "score")),
        annotate(Axis::Rows, "size", found("gene", "size")),
        keep(Axis::Rows, known),
        annotate(Axis::Rows, "m", Named::aggregate("mean", [sized], None)),
    ];
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = methods.iter().fold(matrix_table(&stored), call);
    let plans = block_on(async {
        let lowered = engine.lower(&mt.rows().collect()).await.unwrap();
        engine.physical_plans(&lowered).await.unwrap()
    });
    let plan = plans.last().unwrap();
    let plan = displayable(plan.as_ref()).indent(false).to_string();
    for operator in ["Join", "Repartition", "SortExec", "FilterExec"] {
        assert!(!plan.contains(operator), "{plan}");
    }
    let (computed, predicate) = plan.split_once(PREDICATE).unwrap();
    assert!(predicate.starts_with("take_place("), "{plan}");
    // Two lookups of one key are one search.
    assert_eq!(computed.matches("search(").count(), 1, "{plan}");
}

/// The last plan of the rows with fields of the sites, which are too large to hold.
fn joined_plan(
    partitions: usize,
    of_sites: impl Fn(&dyn Fn(&str) -> Named) -> Vec<Method>,
) -> String {
    let (engine, dataset) = (engine(partitions, 2).with_max_small(0), with_sites());
    let stored = block_on(store(&engine, &dataset, 3)).unwrap();
    let [_, sites] = block_on(store_tables(&engine, &dataset, 2)).unwrap();
    let methods = of_sites(&|name| Named::site(sites.clone(), vec![field("rid")], name));
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = methods.iter().fold(matrix_table(&stored), call);
    let plans = block_on(async {
        let lowered = engine.lower(&mt.rows().collect()).await.unwrap();
        engine.physical_plans(&lowered).await.unwrap()
    });
    let plan = plans.last().unwrap();
    displayable(plan.as_ref()).indent(false).to_string()
}

/// Both scans have the same ranges, and each row's entries are read once.
#[test]
fn a_large_table_is_merged_in_the_order_it_is_stored_in() {
    let depth = |site: &dyn Fn(&str) -> Named| annotate(Axis::Rows, "depth", site("depth"));
    let sized = || Expr::apply("*", [field("y"), field("depth")]);
    let sum = || annotate(Axis::Rows, "x", Named::aggregate("sum", [sized()], None));
    let filtered = |partitions: usize, condition: Expr| {
        let kept = || keep(Axis::Rows, condition.clone());
        joined_plan(partitions, |site| vec![depth(site), kept(), sum()])
    };
    let one = Expr::Literal(HailType::Float64, Value::Float64(1.0));
    let every = [1, 3].map(|partitions| joined_plan(partitions, |site| vec![depth(site), sum()]));
    let known = filtered(3, Expr::apply("is_defined", [field("depth")]));
    let deep = filtered(3, Expr::apply(">", [field("depth"), one]));
    let both = filtered(3, Expr::apply(">", [field("depth"), field("AF")]));
    for plan in every.iter().chain([&known, &deep, &both]) {
        assert_eq!(plan.matches("SortMergeJoinExec").count(), 1, "{plan}");
        assert_eq!(plan.matches("RangesExec").count(), 2, "{plan}");
        assert_eq!(plan.matches(SCAN).count(), 2, "{plan}");
        for operator in ["Repartition", "SortExec", "HashJoin"] {
            assert!(!plan.contains(operator), "{plan}");
        }
    }
    // Only the side without entries has as many rows in a batch as the engine was told.
    assert!(every[1].contains("RangesExec: 3 of rid\n"), "{}", every[1]);
    let of_table = "RangesExec: 3 of pos, 2 rows in a batch\n";
    assert!(every[1].contains(of_table), "{}", every[1]);
    // A condition on the table alone is part of its scan, and then a row has to be found.
    for (plan, predicate) in [(&known, "depth@3 IS NOT NULL"), (&deep, "depth@3 > 1")] {
        assert!(plan.contains("join_type=Inner"), "{plan}");
        assert!(plan.contains(&format!("{PREDICATE}{predicate}")), "{plan}");
        assert!(!plan.contains("FilterExec"), "{plan}");
    }
    // One on both is a filter of the rows, once their entries are read.
    for plan in every.iter().chain([&both]) {
        assert!(plan.contains("join_type=Left"), "{plan}");
    }
    let (filter, _) = both.split_once("SortMergeJoinExec").unwrap();
    assert!(filter.contains("FilterExec"), "{both}");
}

/// Only the partial states are exchanged, and the entries are read once.
#[test]
fn groups_are_one_aggregate_and_join_nothing() {
    let engine = engine(3, 2);
    let stored = block_on(store(&engine, &five_by_four(), 3)).unwrap();
    let mean = Named::aggregate("mean", [field("DP")], None);
    let called = Expr::apply("is_defined", [field("GT")]);
    let count = Named::aggregate("count", [], Some(called));
    let total = Named::aggregate("sum", [field("n")], None);
    let methods = [
        Method::GroupRows(
            vec![("g".into(), field("gene").into())],
            vec![("dp".into(), mean), ("n".into(), count)],
        ),
        annotate(Axis::Rows, "total", total),
    ];
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
    let mt = methods.iter().fold(matrix_table(&stored), call);
    let plans = block_on(async {
        let lowered = engine.lower(&mt.rows().collect()).await.unwrap();
        engine.physical_plans(&lowered).await.unwrap()
    });
    let plan = displayable(plans.last().unwrap().as_ref()).indent(false);
    let plan = plan.to_string();
    let (after, before) = plan.split_once("RepartitionExec").unwrap();
    assert!(after.contains("mode=FinalPartitioned"), "{plan}");
    assert!(before.contains("mode=Partial"), "{plan}");
    assert_eq!(plan.matches("AggregateExec").count(), 2, "{plan}");
    assert_eq!(plan.matches(SCAN).count(), 1, "{plan}");
    // Nothing reads the mean depths.
    assert!(!plan.contains("Join") && !plan.contains("DP"), "{plan}");
}

/// A group is in one partition, as the scan is cut where the key changes.
#[test]
fn groups_by_the_stored_key_move_no_rows() {
    let (dataset, mean) = (with_sites(), Named::aggregate("mean", [field("DP")], None));
    let group = |key: &[&str]| {
        let key = key
            .iter()
            .map(|name| (format!("k_{name}").into(), field(name).into()));
        Method::GroupRows(key.collect(), vec![("dp".into(), mean.clone())])
    };
    let plan = |partitions: usize, key: &[&str]| {
        let engine = engine(partitions, 2);
        let stored = block_on(store(&engine, &dataset, 3)).unwrap();
        let mt = group(key).call(&matrix_table(&stored)).unwrap();
        let plans = block_on(async {
            let lowered = engine.lower(&mt.rows().collect()).await.unwrap();
            engine.physical_plans(&lowered).await.unwrap()
        });
        displayable(plans.last().unwrap().as_ref())
            .indent(false)
            .to_string()
    };
    for (partitions, key) in [(1, vec!["rid"]), (3, vec!["rid"]), (3, vec!["rid", "gene"])] {
        let plan = plan(partitions, &key);
        assert_eq!(plan.matches("AggregateExec").count(), 1, "{plan}");
        assert!(
            plan.contains(&format!("RangesExec: {partitions} of rid")),
            "{plan}"
        );
        for operator in ["Repartition", "Join"] {
            assert!(!plan.contains(operator), "{plan}");
        }
        // Only the genes of each `rid` are not in order.
        assert_eq!(plan.contains("SortExec"), key.len() > 1, "{plan}");
    }
}

/// The first keys of a matrix table and two tables, of which one has the whole key of the rows, and the
/// other its first field.
fn with_two_tables(c: &mut Choices) -> Option<[Dataset; 2]> {
    let (short, whole) = (dataset(c), dataset(c));
    let lengths = [&short.rows, &short.sites, &whole.sites].map(|frame| {
        let (_, dimension) = frame.only_role().unwrap();
        matches!(
            dimension.kind(),
            DimensionKind::Discrete { key: Key::Fields(key), .. } if key.len() == 2
        )
    });
    (lengths == [true, false, true]).then_some([short, whole])
}

/// Both joins are merges in the ranges that the scans have, though DataFusion takes them only for
/// ranges of the whole key of a join.
#[test]
fn joins_by_keys_of_different_lengths_move_no_rows() {
    let ran = Cell::new(0);
    let programs = generated(700, |c| {
        let methods = [c.below(2) == 1, c.below(2) == 1, c.below(2) == 1];
        (with_two_tables(c), methods)
    });
    proptest!(ProptestConfig::with_cases(3000), |(
        (datasets, [short_first, filters, of_cols]) in programs,
        files in 1..5_usize,
        partitions in 1..5_usize,
    )| {
        let Some([dataset, other]) = datasets else { return Ok(()) };
        let engine = engine(partitions, 2);
        let table = |path: &str, of: &Dataset| {
            let path = format!("memory:///{path}");
            let new = new_table(of, "S", &of.sites, files);
            block_on(engine.write(&path, &new)).unwrap();
            Table::new(block_on(engine.open(&path)).unwrap().frame("rows").unwrap())
        };
        let (short, whole) = (table("short", &dataset), table("whole", &other));
        let mut methods = vec![
            annotate(Axis::Rows, "a", Named::site(short, vec![field("rid")], "depth")),
            annotate(Axis::Rows, "b", Named::site(whole, vec![field("rid"), field("gene")], "depth")),
        ];
        if !short_first {
            methods.swap(0, 1);
        }
        if filters {
            methods.insert(1, keep(Axis::Rows, Expr::apply("is_defined", [field("AF")])));
        }
        if of_cols {
            let either = Expr::apply("coalesce", [field("a"), field("b")]);
            methods.push(annotate(Axis::Cols, "x", Named::aggregate("sum", [either], None)));
        }
        let stored = block_on(store(&engine, &dataset, files)).unwrap();
        let call = |mt: MatrixTable, method: &Method| method.call(&mt).unwrap();
        let mt = methods.iter().fold(matrix_table(&stored), call);
        let action = if of_cols { mt.cols().unwrap() } else { mt.rows() }.collect();

        let run = |engine: &Engine| {
            let output = block_on(engine.collect(&action)).unwrap();
            denote(&output.batches, &output.layout).unwrap()
        };
        let expected = run(&engine);
        let engine = engine.with_max_small(0);
        let checked = same(&expected, &run(&engine));
        prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
        block_on(prints_its_stored_plans(&engine, &action)).map_err(TestCaseError::fail)?;
        let plans = block_on(async {
            let lowered = engine.lower(&action).await.unwrap();
            engine.physical_plans(&lowered).await.unwrap()
        });
        let plans = plans.iter().map(|plan| displayable(plan.as_ref()).indent(false).to_string());
        // The columns are sorted after they are unpacked, in another plan.
        let plans = plans.filter(|plan| plan.contains("Join")).collect::<Vec<_>>().join("\n");
        for operator in ["Repartition", "HashJoin", "SortExec"] {
            prop_assert!(!plans.contains(operator), "{}", plans);
        }
        ran.set(ran.get() + usize::from(plans.matches("SortMergeJoinExec").count() == 2));
    });
    let ran = ran.get();
    assert!(ran > 50, "{ran} had two joins");
}
