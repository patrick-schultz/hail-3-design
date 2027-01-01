//! Each aggregator, run through a plan in either form, gives what its own state gives.

use std::cell::Cell;
use std::sync::Arc;

use arrow::array::{ArrayRef, AsArray, BooleanArray, Int64Array, RecordBatch};
use arrow::compute::concat_batches;
use arrow::datatypes::{DataType, Field, Int32Type, Int64Type, Schema};
use datafusion::catalog::MemTable;
use datafusion::catalog::memory::MemorySourceConfig;
use datafusion::common::ScalarValue;
use datafusion::common::tree_node::{TreeNode, TreeNodeRecursion};
use datafusion::datasource::provider_as_source;
use datafusion::functions_aggregate::expr_fn::array_agg;
use datafusion::functions_nested::expr_fn::make_array;
use datafusion::logical_expr::{
    Expr as DfExpr, ExprFunctionExt, JoinType, LogicalPlan, LogicalPlanBuilder, cast, lit,
};
use datafusion::physical_expr::Partitioning;
use datafusion::physical_plan::display::DisplayableExecutionPlan;
use datafusion::physical_plan::empty::EmptyExec;
use datafusion::physical_plan::{
    ExecutionPlan, ExecutionPlanProperties, collect, collect_partitioned, displayable,
};
use datafusion::prelude::{SessionConfig, SessionContext};
use datafusion_proto::bytes::{
    physical_plan_from_bytes_with_extension_codec, physical_plan_to_bytes_with_extension_codec,
};
use datafusion_proto::physical_plan::PhysicalExtensionCodec;
use hail_core::aggregators::{
    Aggregator, Groups, each, over, registry, resolve, scatter, tile_of_first,
};
use hail_core::functions::lists::shared;
use hail_core::testing::values::exact_value;
use hail_core::testing::{Choices, generated};
use hail_core::types::{HailType, Value, from_arrow, to_arrow};
use proptest::prelude::*;

use super::stored::block_on;
use super::stored::engine;
use crate::df_ext::{
    Codec, InTasks, InTasksExec, OrderedUnion, OrderedUnionExec, PackExec, RangesExec,
    TILE_OF_FIRST, aggregate_udf, in_row_udf,
};
use crate::df_ext::{column, unnest};
use crate::lower::Step;

/// An aggregator of the registry with arguments it takes, over rows that hold lists of one length.
#[derive(Debug)]
struct Case {
    name: String,
    aggregator: Arc<dyn Aggregator>,
    weighted: bool,
    types: Vec<HailType>,
    rows: Vec<Vec<Value>>,
}

/// No aggregator that depends on the order of its input, since these plans promise none.
fn case(choices: &mut Choices) -> Case {
    let leaves = registry().iter().map(|(name, _)| *name);
    let leaves: Vec<&str> = leaves.filter(|name| *name != "first").collect();
    let name = *choices.pick(&leaves);
    let numbers = [
        HailType::Int32,
        HailType::Int64,
        HailType::Float32,
        HailType::Float64,
    ];
    let args = match resolve(name, &[]) {
        Some(_) => vec![],
        None if name == "dot" => vec![HailType::Float64; 2],
        None if name == "allele_counts" => vec![HailType::Call],
        None => vec![choices.pick(&numbers).clone()],
    };
    let leaf = resolve(name, &args).expect("it takes a number");
    // Without an argument, only a weight says how many rows there are.
    let weighted = args.is_empty() || choices.below(2) == 1;
    let mut types = args;
    types.extend(weighted.then_some(HailType::Bool));

    let combinator = choices.below(4);
    let (name, aggregator) = match combinator {
        0 => (name.into(), leaf),
        1 => (format!("over({name})"), over(leaf)),
        2 => (format!("each({name})"), each(leaf)),
        _ => (format!("scatter({name})"), scatter(leaf)),
    };
    let count = choices.below(8);
    // How many places there are to send to, which every row says.
    let places = 1 + choices.below(3);
    let mut row = || {
        let length = choices.below(4);
        let mut value = |ty| match combinator {
            0 => exact_value(choices, ty),
            _ => Value::Array((0..length).map(|_| exact_value(choices, ty)).collect()),
        };
        let values: Vec<Value> = types.iter().map(&mut value).collect();
        if combinator < 3 {
            return values;
        }
        let place = |choices: &mut Choices| match choices.below(places + 1) {
            0 => Value::NA,
            place => Value::Int64(place as i64 - 1),
        };
        let sent = Value::Array((0..length).map(|_| place(choices)).collect());
        let count = Value::Int64(places as i64);
        [sent, count].into_iter().chain(values).collect()
    };
    let rows = (0..count).map(|_| row()).collect();
    if combinator > 0 {
        types = types.into_iter().map(HailType::array).collect();
    }
    if combinator == 3 {
        types.splice(0..0, [HailType::array(HailType::Int64), HailType::Int64]);
    }
    Case {
        name,
        aggregator,
        weighted,
        types,
        rows,
    }
}

impl Case {
    fn columns(&self, rows: &[Vec<Value>]) -> Vec<ArrayRef> {
        let column = |(i, ty): (usize, &HailType)| {
            let values: Vec<Value> = rows.iter().map(|row| row[i].clone()).collect();
            to_arrow(ty, &values)
        };
        self.types.iter().enumerate().map(column).collect()
    }

    /// The result for these rows as one group.
    fn alone(&self, rows: &[Vec<Value>]) -> Value {
        let columns = self.columns(rows);
        let (args, weight) = match columns.split_last() {
            Some((weight, args)) if self.weighted => (args, Some(weight)),
            _ => (&columns[..], None),
        };
        let mut state = self.aggregator.state();
        let groups = vec![0; rows.len()];
        state
            .update(args, Groups::Explicit(&groups), weight, 1)
            .unwrap();
        from_arrow(
            &self.aggregator.signature().result,
            state.finish(1).as_ref(),
        )
        .remove(0)
    }

    /// The column that a plan over these rows gives, with each row in a batch and the batches spread
    /// over three partitions.
    fn through_a_plan(
        &self,
        build: impl Fn(Vec<DfExpr>) -> DfExpr,
        is_aggregate: bool,
    ) -> Vec<Value> {
        let field = |(i, ty): (usize, &HailType)| Field::new(format!("a{i}"), ty.arrow(), true);
        let schema = Arc::new(Schema::new(
            self.types.iter().enumerate().map(field).collect::<Vec<_>>(),
        ));
        let mut partitions = vec![vec![]; 3];
        for (i, row) in self.rows.iter().enumerate() {
            let columns = self.columns(std::slice::from_ref(row));
            // Consecutive rows, so that the partitions in turn are the rows in order.
            partitions[i * 3 / self.rows.len()]
                .push(RecordBatch::try_new(Arc::clone(&schema), columns).unwrap());
        }
        let args = (0..self.types.len())
            .map(|i| column(&format!("a{i}")))
            .collect();
        let result = build(args).alias("result");
        let context =
            SessionContext::new_with_config(SessionConfig::new().with_target_partitions(3));
        let table = Arc::new(MemTable::try_new(schema, partitions).unwrap());
        let rows = context.read_table(table).unwrap();
        let plan = if is_aggregate {
            rows.aggregate(vec![], vec![result])
        } else {
            rows.select(vec![result])
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let partitions = runtime
            .block_on(plan.unwrap().collect_partitioned())
            .unwrap();
        let ty = &self.aggregator.signature().result;
        let batches = partitions.iter().flatten();
        batches
            .flat_map(|batch| from_arrow(ty, batch.column(0).as_ref()))
            .collect()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn an_aggregate_over_rows_gives_what_the_state_gives(case in generated(120, case)) {
        let found = case.through_a_plan(
            |args| {
                let (name, aggregator) = (case.name.clone(), Arc::clone(&case.aggregator));
                aggregate_udf(name, aggregator, case.weighted).call(args)
            },
            true,
        );
        prop_assert_eq!(found, vec![case.alone(&case.rows)]);
    }

    #[test]
    fn an_aggregate_within_each_row_gives_what_the_state_gives(case in generated(120, case)) {
        let found = case.through_a_plan(
            |args| {
                let (name, aggregator) = (case.name.clone(), Arc::clone(&case.aggregator));
                in_row_udf(name, aggregator, case.weighted).call(args)
            },
            false,
        );
        let expected: Vec<Value> =
            case.rows.iter().map(|row| case.alone(std::slice::from_ref(row))).collect();
        prop_assert_eq!(found, expected);
    }
}

/// Rows of groups `0..4`, which are in order if `sorted`, with a filter if there is one for each.
#[derive(Debug)]
struct InGroups {
    case: Case,
    groups: Vec<i64>,
    sorted: bool,
    filter: Option<Vec<Option<bool>>>,
    /// Whether the first of two aggregates gives up on finding rows of one group.
    skips: bool,
    /// Whether the weight is `true` for each row, and is written so. DataFusion gives such an argument
    /// for the rows that the filter drops too, where a column is NULL.
    literal: bool,
}

fn in_groups(choices: &mut Choices) -> InGroups {
    // What is drawn last may be the same every time.
    let mut options = [false; 4];
    options.fill_with(|| choices.below(2) == 1);
    let [sorted, filters, skips, literal] = options;
    let mut groups: Vec<i64> = (0..28).map(|_| *choices.pick(&[0, 1, 2, 3])).collect();
    let filter = (0..28).map(|_| *choices.pick(&[Some(true), Some(false), None]));
    let filter: Vec<_> = filter.collect();
    let mut case = case(choices);
    // Enough of them for several batches in each partition.
    case.rows = vec![case.rows; 4].concat();
    let literal = literal && case.weighted && case.types.last() == Some(&HailType::Bool);
    for weight in case.rows.iter_mut().filter_map(|row| row.last_mut()) {
        if literal {
            *weight = Value::Bool(true);
        }
    }
    groups.truncate(case.rows.len());
    if sorted {
        groups.sort_unstable();
    }
    InGroups {
        groups,
        sorted,
        filter: filters.then_some(filter),
        skips,
        literal,
        case,
    }
}

impl InGroups {
    /// The groups there are with their results, and the plan after it ran.
    fn through_a_plan(&self, partitions: usize) -> (Vec<(i64, Value)>, Arc<dyn ExecutionPlan>) {
        let case = &self.case;
        let field = |(i, ty): (usize, &HailType)| Field::new(format!("a{i}"), ty.arrow(), true);
        let mut fields = vec![
            Field::new("g", DataType::Int64, false),
            Field::new("keep", DataType::Boolean, true),
        ];
        fields.extend(case.types.iter().enumerate().map(field));
        let schema = Arc::new(Schema::new(fields));
        let mut batches = vec![vec![]; partitions];
        for (i, row) in case.rows.iter().enumerate() {
            let keep = self.filter.as_ref().map_or(Some(true), |filter| filter[i]);
            let mut columns: Vec<ArrayRef> = vec![
                Arc::new(Int64Array::from(vec![self.groups[i]])),
                // There is a value where it is NULL, which says to keep the row.
                Arc::new(BooleanArray::new(
                    vec![keep.unwrap_or(true)].into(),
                    Some(vec![keep.is_some()].into()),
                )),
            ];
            columns.extend(case.columns(std::slice::from_ref(row)));
            let batch = RecordBatch::try_new(Arc::clone(&schema), columns).unwrap();
            batches[i * partitions / case.rows.len()].push(batch);
        }
        // Two rows at a time, so that a batch can have two groups.
        let pairs = |rows: &Vec<RecordBatch>| {
            let pairs = rows
                .chunks(2)
                .map(|pair| concat_batches(&schema, pair).unwrap());
            pairs.collect::<Vec<_>>()
        };
        let batches = batches.iter().map(pairs).collect();
        let mut table = MemTable::try_new(Arc::clone(&schema), batches).unwrap();
        if self.sorted {
            table = table.with_sort_order(vec![vec![column("g").sort(true, false)]]);
        }
        let mut config = SessionConfig::new().with_target_partitions(partitions);
        if self.skips {
            let options = &mut config.options_mut().execution;
            options.skip_partial_aggregation_probe_rows_threshold = 1;
            options.skip_partial_aggregation_probe_ratio_threshold = 0.0;
        }
        let context = SessionContext::new_with_config(config);
        let args = (0..case.types.len()).map(|i| match self.literal {
            true if i + 1 == case.types.len() => lit(true),
            _ => column(&format!("a{i}")),
        });
        let udf = aggregate_udf(
            case.name.clone(),
            Arc::clone(&case.aggregator),
            case.weighted,
        );
        let mut result = udf.call(args.collect());
        if self.filter.is_some() {
            result = result.filter(column("keep")).build().unwrap();
        }
        let rows = context.read_table(Arc::new(table)).unwrap();
        let rows = rows.aggregate(vec![column("g")], vec![result.alias("result")]);
        let rows = rows.unwrap();
        block_on(async {
            let plan = rows.create_physical_plan().await.unwrap();
            let batches = collect(Arc::clone(&plan), context.task_ctx())
                .await
                .unwrap();
            let ty = &case.aggregator.signature().result;
            let found = batches.iter().flat_map(|batch| {
                let groups = batch
                    .column(0)
                    .as_primitive::<Int64Type>()
                    .values()
                    .to_vec();
                groups
                    .into_iter()
                    .zip(from_arrow(ty, batch.column(1).as_ref()))
            });
            let mut found: Vec<_> = found.collect();
            found.sort_by_key(|(group, _)| *group);
            (found, plan)
        })
    }

    fn expected(&self) -> Vec<(i64, Value)> {
        let mut groups = self.groups.clone();
        groups.sort_unstable();
        groups.dedup();
        let result = |group: i64| {
            let rows = (0..self.groups.len()).filter(|&i| {
                let kept = self
                    .filter
                    .as_ref()
                    .is_none_or(|filter| filter[i] == Some(true));
                self.groups[i] == group && kept
            });
            let rows: Vec<_> = rows.map(|i| self.case.rows[i].clone()).collect();
            (group, self.case.alone(&rows))
        };
        groups.into_iter().map(result).collect()
    }
}

#[test]
fn an_aggregate_by_key_gives_what_the_state_gives_for_each_group() {
    let (in_order, skipped) = (Cell::new(0), Cell::new(0));
    let programs = generated(200, in_groups);
    proptest!(ProptestConfig::with_cases(1000), |(rows in programs, partitions in 1..4_usize)| {
        let (found, plan) = rows.through_a_plan(partitions);
        let plan = DisplayableExecutionPlan::with_metrics(plan.as_ref()).indent(false).to_string();
        prop_assert_eq!(found, rows.expected(), "{}", plan);
        let skips = plan.split("skipped_aggregation_rows=").nth(1);
        skipped.set(skipped.get() + usize::from(skips.is_some_and(|rows| !rows.starts_with('0'))));
        in_order.set(in_order.get() + usize::from(plan.contains("group_clustering_mode=Full")));
    });
    // A group is given out once the next one starts, or a row is a state by itself.
    let (in_order, skipped) = (in_order.get(), skipped.get());
    assert!(
        in_order > 100 && skipped > 50,
        "{in_order} in order, {skipped} skipped"
    );
}

/// Another process has the name of an aggregator, and the types of its arguments.
#[test]
fn an_aggregator_can_be_sent() {
    proptest!(ProptestConfig::with_cases(200), |(case in generated(100, case))| {
        let (name, aggregator) = (&case.name, &case.aggregator);
        let over_rows = aggregate_udf(name.clone(), Arc::clone(aggregator), case.weighted);
        let in_row = in_row_udf(name.clone(), Arc::clone(aggregator), case.weighted);
        let (mut one, mut other) = (vec![], vec![]);
        Codec.try_encode_udaf(&over_rows, &mut one).unwrap();
        Codec.try_encode_udf(&in_row, &mut other).unwrap();
        let one = Codec.try_decode_udaf(name, &one).unwrap();
        let other = Codec.try_decode_udf(name, &other).unwrap();
        prop_assert_eq!(one.as_ref(), &over_rows);
        prop_assert_eq!(other.as_ref(), &in_row);
    });
}

/// Another process has the ranges with their cuts, which can be by fewer fields than the key has.
#[test]
fn ranges_can_be_sent() {
    let fields = [
        Field::new("a", DataType::Utf8, true),
        Field::new("b", DataType::Boolean, true),
        Field::new("c", DataType::Int64, true),
        Field::new("d", DataType::Int32, true),
    ];
    let schema = Arc::new(Schema::new(fields.to_vec()));
    let input = Arc::new(EmptyExec::new(schema));
    let cut = |a: &str, b: bool, c: i64, d: i32| {
        let (a, b) = (ScalarValue::from(a), ScalarValue::from(b));
        vec![d.into(), c.into(), b, a]
    };
    let cuts = [cut("", true, i64::MIN, -1), cut("é", false, 7, 5)];
    let context = SessionContext::new().task_ctx();
    for (count, length) in [(0, 0), (1, 1), (2, 2), (2, 4)] {
        let cuts = cuts[..count].iter().map(|cut| cut[..length].to_vec());
        let ranges = RangesExec::try_new(Arc::clone(&input) as _, vec![3, 2, 1, 0], cuts.collect());
        let ranges = ranges
            .unwrap()
            .with_rows_in_a_batch((count > 0).then_some(length));
        let ranges: Arc<dyn ExecutionPlan> = Arc::new(ranges);
        let sent =
            physical_plan_to_bytes_with_extension_codec(Arc::clone(&ranges), &Codec).unwrap();
        let found = physical_plan_from_bytes_with_extension_codec(&sent, &context, &Codec).unwrap();
        assert_eq!(format!("{found:?}"), format!("{ranges:?}"));
    }
}

/// Rows of a key, the number of their input and their place in it.
type Row = (Option<i64>, i64, i64);

/// Two or three inputs in the order of their keys, `NA` last, and the keys where partitions start.
fn sorted_inputs(choices: &mut Choices) -> (Vec<Vec<Row>>, Vec<i64>) {
    let mut cuts: Vec<i64> = (0..choices.below(3))
        .map(|_| i64::try_from(choices.below(6)).unwrap())
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let count = 2 + choices.below(2);
    let mut input = |input: usize| {
        let mut keys: Vec<Option<i64>> = (0..choices.below(12))
            .map(|_| i64::try_from(choices.below(7)).unwrap())
            .map(|key| (key < 6).then_some(key))
            .collect();
        keys.sort_unstable_by_key(|key| (key.is_none(), *key));
        let rows = keys.into_iter().enumerate();
        let number = |i: usize| i64::try_from(i).unwrap();
        rows.map(|(i, key)| (key, number(input), number(i)))
            .collect()
    };
    ((0..count).map(&mut input).collect(), cuts)
}

/// The rows as batches of two.
fn batches(rows: &[Row]) -> (Arc<Schema>, Vec<RecordBatch>) {
    let field = |name| Field::new(name, DataType::Int64, name == "k");
    let schema = Arc::new(Schema::new(
        ["k", "input", "i", "unread"].map(field).to_vec(),
    ));
    let batch = |rows: &[Row]| {
        let columns: Vec<ArrayRef> = vec![
            Arc::new(Int64Array::from_iter(rows.iter().map(|row| row.0))),
            Arc::new(Int64Array::from_iter_values(rows.iter().map(|row| row.1))),
            Arc::new(Int64Array::from_iter_values(rows.iter().map(|row| row.2))),
            Arc::new(Int64Array::from(vec![0; rows.len()])),
        ];
        RecordBatch::try_new(Arc::clone(&schema), columns).unwrap()
    };
    let batches = rows.chunks(2).map(batch).collect();
    (schema, batches)
}

fn rows_of(batches: &[RecordBatch]) -> Vec<Row> {
    let rows = batches.iter().flat_map(|batch| {
        let [k, input, i] = [0, 1, 2].map(|i| batch.column(i).as_primitive::<Int64Type>().clone());
        (0..batch.num_rows())
            .map(move |row| (k.iter().nth(row).unwrap(), input.value(row), i.value(row)))
    });
    rows.collect()
}

/// In the order of the key, then of the inputs, then of each input.
fn in_order(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by_key(|(key, input, i)| (key.is_none(), *key, *input, *i));
    rows
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// Partition `i` has the rows that every input has in range `i`, and that is what it declares.
    #[test]
    fn an_ordered_union_merges_the_same_ranges_of_its_inputs(
        (inputs, cuts) in generated(60, sorted_inputs),
        // Some stretches of rows are passed on, and some are put together.
        batch_size in 1..8_usize,
    ) {
        let part_of = |key: Option<i64>| {
            key.map_or(cuts.len(), |key| cuts.iter().filter(|cut| **cut <= key).count())
        };
        let ranges = inputs.iter().map(|rows| -> Arc<dyn ExecutionPlan> {
            // A partition of a scan can have rows of its neighbours, which are cut off.
            let (schema, all) = batches(rows);
            let partitions = vec![all; cuts.len() + 1];
            let scan = MemorySourceConfig::try_new_exec(&partitions, schema, None).unwrap();
            let at = cuts.iter().map(|cut| vec![ScalarValue::from(*cut)]);
            Arc::new(RangesExec::try_new(scan, vec![0], at.collect()).unwrap())
        });
        let ranges: Vec<_> = ranges.collect();
        let union = OrderedUnionExec::try_new(ranges.clone(), vec![0]).unwrap();
        let union: Arc<dyn ExecutionPlan> = Arc::new(union);
        prop_assert_eq!(union.output_partitioning(), ranges[0].output_partitioning());
        let config = SessionConfig::new().with_batch_size(batch_size);
        let context = SessionContext::new_with_config(config).task_ctx();
        let found = block_on(collect_partitioned(union, context));
        let found: Vec<Vec<Row>> = found.unwrap().iter().map(|rows| rows_of(rows)).collect();
        let expected = (0..=cuts.len()).map(|part| {
            in_order(inputs.concat().into_iter().filter(|row| part_of(row.0) == part).collect())
        });
        prop_assert_eq!(found, expected.collect::<Vec<_>>());
    }

    /// Filters and unused columns are left to the inputs, and nothing is sorted.
    #[test]
    fn an_ordered_union_lets_filters_and_columns_through(
        (inputs, _) in generated(60, sorted_inputs)
    ) {
        // Of an input that ends in a projection, DataFusion drops a column that only its filter reads.
        // Of the others it does not.
        let scan = |(input, rows): (usize, &Vec<Row>)| -> LogicalPlan {
            let (schema, batches) = batches(rows);
            let table = MemTable::try_new(schema, vec![batches]).unwrap();
            let table = table.with_sort_order(vec![vec![column("k").sort(true, false)]]);
            let scan = LogicalPlanBuilder::scan("t", provider_as_source(Arc::new(table)), None);
            let scan = scan.unwrap();
            let next = (column("i") + lit(1_i64)).alias("i");
            let scan = match input {
                1 => scan.project([column("k"), column("input"), next, column("unread")]).unwrap(),
                _ => scan,
            };
            scan.build().unwrap()
        };
        let scans = inputs.iter().enumerate().map(scan).collect();
        let union = OrderedUnion::try_new(scans, vec!["k".into()]);
        let plan = LogicalPlanBuilder::from(union.unwrap().into_plan())
            .filter(column("input").eq(lit(1_i64))).unwrap()
            .project([column("i")]).unwrap().build().unwrap();
        let engine = engine(1, 2);
        let frame = engine.frame(&Step { plan, width: 1 }, None);
        let context = Arc::new(frame.task_ctx());
        let (plan, found) = block_on(async {
            let plan = frame.create_physical_plan().await.unwrap();
            let found = collect(Arc::clone(&plan), context).await.unwrap();
            (plan, found)
        });
        let shown = DisplayableExecutionPlan::new(plan.as_ref()).indent(false).to_string();
        let (above, below) = shown.split_once("OrderedUnionExec").unwrap();
        prop_assert!(!above.contains("FilterExec") && !shown.contains("SortExec"), "{}", shown);
        prop_assert_eq!(below.matches("FilterExec").count(), inputs.len(), "{}", shown);
        let mut columns = vec![];
        plan.apply(|plan| {
            if let Some(union) = plan.downcast_ref::<OrderedUnionExec>() {
                let schema = union.schema();
                columns.extend(schema.fields().iter().map(|field| field.name().clone()));
            }
            Ok(TreeNodeRecursion::Continue)
        }).unwrap();
        prop_assert_eq!(columns, ["k", "i"]);
        let found = found.iter().flat_map(|batch| batch.column(0).as_primitive::<Int64Type>().values().to_vec());
        let expected = (1_i64..).take(inputs[1].len());
        prop_assert_eq!(found.collect::<Vec<_>>(), expected.collect::<Vec<_>>());
    }
}

#[test]
fn an_ordered_union_can_be_sent_and_needs_inputs_that_match() {
    let input = |fields: &[(&str, DataType)]| -> Arc<dyn ExecutionPlan> {
        let fields = fields.iter();
        let fields = fields.map(|(name, ty)| Field::new(*name, ty.clone(), true));
        Arc::new(EmptyExec::new(Arc::new(Schema::new(
            fields.collect::<Vec<_>>(),
        ))))
    };
    let one = || input(&[("a", DataType::Utf8), ("b", DataType::Int64)]);
    let union = OrderedUnionExec::try_new(vec![one(), one(), one()], vec![1, 0]).unwrap();
    let union: Arc<dyn ExecutionPlan> = Arc::new(union);
    let sent = physical_plan_to_bytes_with_extension_codec(Arc::clone(&union), &Codec).unwrap();
    let context = SessionContext::new().task_ctx();
    let found = physical_plan_from_bytes_with_extension_codec(&sent, &context, &Codec).unwrap();
    let show = |plan: &Arc<dyn ExecutionPlan>| {
        let plan = DisplayableExecutionPlan::new(plan.as_ref());
        plan.indent(true).to_string()
    };
    assert_eq!(show(&found), show(&union));

    let other = input(&[("a", DataType::Utf8), ("b", DataType::Int32)]);
    assert!(OrderedUnionExec::try_new(vec![one(), other], vec![0]).is_err());
    let two = Arc::new(EmptyExec::new(one().schema()).with_partitions(2));
    assert!(OrderedUnionExec::try_new(vec![one(), two], vec![0]).is_err());
}

/// Every row is in one of the partitions, with those of the partitions next to its own.
#[test]
fn rows_are_brought_together_in_a_few_tasks() {
    let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Int64, false)]));
    let batch = |x: i64| {
        let column: ArrayRef = Arc::new(Int64Array::from(vec![x]));
        RecordBatch::try_new(Arc::clone(&schema), vec![column]).unwrap()
    };
    let in_tasks = |partitions: i64, count: usize| -> Arc<dyn ExecutionPlan> {
        // Partition `i` has the rows `10 i`, `10 i + 1` and `10 i + 2`.
        let rows = (0..partitions).map(|i| (0..3).map(|j| batch(10 * i + j)).collect());
        let rows: Vec<Vec<RecordBatch>> = rows.collect();
        let scan = MemorySourceConfig::try_new_exec(&rows, Arc::clone(&schema), None);
        Arc::new(InTasksExec::new(scan.unwrap(), count))
    };
    let context = SessionContext::new().task_ctx();
    for (partitions, count) in [(5, 2), (5, 1), (2, 4), (3, 3), (1, 1), (7, 3)] {
        let plan = in_tasks(partitions, count);
        let found = block_on(collect_partitioned(plan, Arc::clone(&context))).unwrap();
        assert_eq!(found.len(), count.min(usize::try_from(partitions).unwrap()));
        let mut rows = Vec::new();
        for partition in &found {
            let columns = partition.iter().map(|batch| batch.column(0));
            let values = columns.flat_map(|column| column.as_primitive::<Int64Type>().values());
            let mut values: Vec<i64> = values.copied().collect();
            values.sort_unstable();
            assert!(!values.is_empty());
            rows.extend(values);
        }
        let expected = (0..partitions).flat_map(|i| (0..3).map(move |j| 10 * i + j));
        assert_eq!(rows, expected.collect::<Vec<_>>());
    }

    let plan = in_tasks(5, 2);
    let sent = physical_plan_to_bytes_with_extension_codec(
        Arc::new(InTasksExec::new(Arc::new(EmptyExec::new(plan.schema())), 2)),
        &Codec,
    );
    let found = physical_plan_from_bytes_with_extension_codec(&sent.unwrap(), &context, &Codec);
    let found = displayable(found.unwrap().as_ref())
        .indent(false)
        .to_string();
    assert!(found.starts_with("InTasksExec: 2"), "{found}");
}

/// An error in one of several partitions is the error of the task.
#[test]
fn a_task_of_several_partitions_fails_if_one_does() {
    let batch = |x: i64| {
        let column: ArrayRef = Arc::new(Int64Array::from(vec![x]));
        RecordBatch::try_from_iter([("x", column)]).unwrap()
    };
    let partitions = vec![vec![batch(1)], vec![batch(0)], vec![batch(2)]];
    let table = MemTable::try_new(batch(0).schema(), partitions).unwrap();
    let rows = LogicalPlanBuilder::scan("t", provider_as_source(Arc::new(table)), None).unwrap();
    let inverse = (lit(1_i64) / column("x")).alias("y");
    let rows = rows.project([inverse]).unwrap().build().unwrap();
    let step = Step {
        plan: InTasks::new(rows, 1).into_plan(),
        width: 1,
    };
    let result = block_on(engine(3, 2).frame(&step, None).collect());
    let error = result.unwrap_err().to_string();
    assert!(error.contains("Divide by zero"), "{error}");
}

/// A tile for each of three groups that arrive in order, a few rows of one at a time.
/// It holds in Arrow's kernels and in the merge join, so a release of either could end it.
#[test]
fn a_merge_join_does_not_copy_shared_lists() {
    const LENGTH: usize = 1000;
    const ROWS: usize = 5000;
    let table = |names: [&str; 2], columns: [Vec<i64>; 2]| {
        let columns = columns.map(|values| Arc::new(Int64Array::from(values)) as ArrayRef);
        let batch = RecordBatch::try_from_iter(names.into_iter().zip(columns)).unwrap();
        let table = MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap();
        LogicalPlanBuilder::scan(names[0], provider_as_source(Arc::new(table)), None).unwrap()
    };
    let numbers = |count: usize, of: fn(i64) -> i64| -> Vec<i64> {
        (0..i64::try_from(count).unwrap()).map(of).collect()
    };
    let lists = table(
        ["k", "x"],
        [
            numbers(3 * LENGTH, |i| i / 1000),
            numbers(3 * LENGTH, |i| i),
        ],
    );
    let by_x = vec![column("x").sort(true, false)];
    let list = array_agg(column("x")).order_by(by_x).build().unwrap();
    let lists = lists
        .aggregate([column("k")], [list.alias("list")])
        .unwrap();
    let list = shared(column("list"), &DataType::Int64).alias("list");
    let lists = lists.project([column("k"), list]).unwrap().build().unwrap();
    let rows = table(
        ["of", "i"],
        [numbers(3 * ROWS, |i| i / 5000), numbers(3 * ROWS, |i| i)],
    );
    let on = (vec!["of"], vec!["k"]);
    let plan = rows.join(lists, JoinType::Inner, on, None).unwrap();
    let step = Step {
        plan: plan.build().unwrap(),
        width: 1,
    };
    let (shown, found) = block_on(async {
        let frame = engine(2, 1024).frame(&step, None);
        let context = Arc::new(frame.task_ctx());
        let plan = frame.create_physical_plan().await.unwrap();
        let shown = DisplayableExecutionPlan::new(plan.as_ref()).indent(false);
        (
            shown.to_string(),
            collect(Arc::clone(&plan), context).await.unwrap(),
        )
    });
    assert!(shown.contains("SortMergeJoinExec"), "{shown}");
    assert_eq!(
        found.iter().map(RecordBatch::num_rows).sum::<usize>(),
        3 * ROWS
    );
    let values = found.iter().map(|batch| {
        let lists = batch.column_by_name("list").unwrap();
        lists.as_list_view::<i32>().values().len()
    });
    // A copy for each row would be 15 million.
    let values: usize = values.sum();
    assert!(
        values <= found.len() * 4 * 3 * LENGTH,
        "{values} in {} batches",
        found.len()
    );
}

/// Each of two inputs has 1000 rows of each of three keys, in batches of 256.
#[test]
fn an_ordered_union_does_not_copy_long_stretches() {
    const SIZE: usize = 256;
    let schema = Arc::new(Schema::new(vec![Field::new("k", DataType::Int64, false)]));
    let input = || {
        let keys: Vec<i64> = (0..3000).map(|i| i / 1000).collect();
        let batches = keys.chunks(SIZE).map(|keys| {
            let column: ArrayRef = Arc::new(Int64Array::from(keys.to_vec()));
            RecordBatch::try_new(Arc::clone(&schema), vec![column]).unwrap()
        });
        batches.collect::<Vec<_>>()
    };
    let inputs = [input(), input()];
    let scans = inputs.iter().map(|batches| -> Arc<dyn ExecutionPlan> {
        let batches = std::slice::from_ref(batches);
        MemorySourceConfig::try_new_exec(batches, Arc::clone(&schema), None).unwrap()
    });
    let union = OrderedUnionExec::try_new(scans.collect(), vec![0]).unwrap();
    let config = SessionConfig::new().with_batch_size(SIZE);
    let context = SessionContext::new_with_config(config).task_ctx();
    let found = block_on(collect(Arc::new(union), context)).unwrap();
    let keys = |batch: &RecordBatch| batch.column(0).as_primitive::<Int64Type>().values().clone();
    let is_shared = |batch: &&RecordBatch| {
        let start = keys(batch).as_ptr();
        let mut stored = inputs.iter().flatten();
        stored.any(|stored| keys(stored).as_ptr_range().contains(&start))
    };
    let count = |rows: usize, batch: &RecordBatch| rows + batch.num_rows();
    assert_eq!(found.iter().fold(0, count), 6000);
    let shared = found.iter().filter(is_shared).fold(0, count);
    assert!(shared > 4500, "{shared} of 6000 rows were not copied");
}

/// A row of a tile is a list, and DataFusion's `Unnest` would write out the elements of each.
#[test]
fn an_unnest_does_not_copy_the_rows_of_a_tile() {
    let ty = HailType::array(HailType::array(HailType::Int32));
    let row = |row: i32| Value::Array((0..10).map(|col| Value::Int32(10 * row + col)).collect());
    let tile = |rows: std::ops::Range<i32>| Value::Array(rows.map(row).collect());
    let tiles = to_arrow(&ty, &[tile(0..5), tile(5..9)]);
    let places = to_arrow(
        &HailType::array(HailType::Int64),
        &[5, 4].map(|rows| Value::Array((0..rows).map(Value::Int64).collect())),
    );
    let batch = RecordBatch::try_from_iter([("tile", Arc::clone(&tiles)), ("at", places)]).unwrap();
    let table = MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap();
    let plan = LogicalPlanBuilder::scan("t", provider_as_source(Arc::new(table)), None);
    let plan = plan.unwrap().build().unwrap();
    let plan = unnest(plan, &["tile".into(), "at".into()]).unwrap();
    let frame = engine(1, 2).frame(&Step { plan, width: 1 }, None);
    let found = block_on(frame.collect()).unwrap();
    let elements = |lists: &ArrayRef| {
        let values = lists.as_list::<i32>().values();
        values
            .as_primitive::<Int32Type>()
            .values()
            .inner()
            .data_ptr()
    };
    for batch in &found {
        let rows = batch.column_by_name("tile").unwrap();
        assert_eq!(elements(rows), elements(tiles.as_list::<i32>().values()));
    }
    let rows = found.iter().flat_map(|batch| {
        let rows = batch.column_by_name("tile").unwrap();
        from_arrow(&HailType::array(HailType::Int32), rows.as_ref())
    });
    assert_eq!(
        rows.collect::<Vec<_>>(),
        (0..9).map(row).collect::<Vec<_>>()
    );
}

#[test]
fn a_tile_is_given_out_when_its_group_is_done() {
    let tile = |name: &str| tile_of_first(&HailType::Int32).map(|tile| (name.to_string(), tile));
    let (name, tile) = tile(TILE_OF_FIRST).unwrap();
    let udf = aggregate_udf(name.clone(), tile, false);
    let mut sent = vec![];
    Codec.try_encode_udaf(&udf, &mut sent).unwrap();
    let udf = Codec.try_decode_udaf(&name, &sent).unwrap();

    // Row `r` of group `g` has `10 * g + r` in column `r % 2`, from row `r` on, of 5 by 2.
    let rows: Vec<[i64; 7]> = (0..3)
        .flat_map(|g| (0..5).map(move |r| [g, r, 5, 5, r % 2, 2, 10 * g + r]))
        .collect();
    let names = ["g", "from", "to", "rows", "col", "cols", "x"];
    let fields = names.map(|name| Field::new(name, DataType::Int64, false));
    let schema = Arc::new(Schema::new(fields.to_vec()));
    let batches = rows.chunks(2).map(|rows| {
        let column = |i: usize| -> ArrayRef {
            Arc::new(Int64Array::from_iter_values(rows.iter().map(|row| row[i])))
        };
        RecordBatch::try_new(Arc::clone(&schema), (0..7).map(column).collect()).unwrap()
    });
    let table = MemTable::try_new(Arc::clone(&schema), vec![batches.collect()]).unwrap();
    let table = table.with_sort_order(vec![vec![column("g").sort(true, false)]]);
    let context = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(1));
    let mut args: Vec<DfExpr> = names[1..6].iter().map(|name| column(name)).collect();
    args.push(cast(column("x"), DataType::Int32));
    for i in [0, 1, 5] {
        args[i] = make_array(vec![args[i].clone()]);
    }
    let frame = context.read_table(Arc::new(table)).unwrap();
    let frame = frame.aggregate(vec![column("g")], vec![udf.call(args).alias("tile")]);
    let batches = block_on(frame.unwrap().collect()).unwrap();
    assert_eq!(batches.len(), 3, "each group is given out by itself");
    let ty = HailType::array(HailType::array(HailType::Int32));
    let found = batches
        .iter()
        .flat_map(|batch| from_arrow(&ty, batch.column(1).as_ref()));
    let int = |x: i32| Value::Int32(x);
    let expected = (0..3).map(|g| {
        let row = |r: i32| {
            let odd = if r == 0 { Value::NA } else { int(10 * g + 1) };
            Value::Array(vec![int(10 * g), odd])
        };
        Value::Array((0..5).map(row).collect())
    });
    assert_eq!(found.collect::<Vec<_>>(), expected.collect::<Vec<_>>());
}

/// Two columns of a key and one that is not, in the order of the key, in batches that end anywhere.
fn in_batches(choices: &mut Choices) -> (Vec<Row>, Vec<usize>) {
    let small = |choices: &mut Choices, below: usize| i64::try_from(choices.below(below)).unwrap();
    let mut rows: Vec<Row> = (0..choices.below(30))
        .map(|_| {
            let key = Some(small(choices, 4)).filter(|key| *key < 3);
            (key, small(choices, 3), small(choices, 100))
        })
        .collect();
    rows.sort_by_key(|(key, other, _)| (key.is_none(), *key, *other));
    let ends = (0..choices.below(8)).map(|_| choices.below(rows.len() + 1));
    let mut ends: Vec<usize> = ends.collect();
    ends.extend([0, rows.len()]);
    ends.sort_unstable();
    (rows, ends)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// The rows of a key are one row, wherever the batches of the input end.
    #[test]
    fn stored_rows_are_given_as_lists((rows, ends) in generated(110, in_batches), by_both: bool) {
        let schema = batches(&rows).0;
        let parts = ends.windows(2).map(|ends| {
            let (_, parts) = batches(&rows[ends[0]..ends[1]]);
            concat_batches(&schema, &parts).unwrap()
        });
        let scan = MemorySourceConfig::try_new_exec(&[parts.collect()], Arc::clone(&schema), None);
        let key = if by_both { vec![0, 1] } else { vec![0] };
        let at = vec![];
        let scan = RangesExec::try_new(scan.unwrap(), key.clone(), at).unwrap();
        let pack = PackExec::try_new(Arc::new(scan), key, 1000).unwrap();
        let context = SessionContext::new().task_ctx();
        let found = block_on(collect(Arc::new(pack.clone()), context)).unwrap();
        prop_assert!(found.iter().all(|batch| batch.num_rows() > 0));
        let found = concat_batches(&pack.schema(), &found).unwrap();

        let of = |row: &Row| (row.0, by_both.then_some(row.1));
        let expected: Vec<&[Row]> = rows.chunk_by(|a, b| of(a) == of(b)).collect();
        prop_assert_eq!(found.num_rows(), expected.len());
        let int = |value: i64| Value::Int64(value);
        let list = HailType::array(HailType::Int64);
        let columns = [HailType::Int64, if by_both { HailType::Int64 } else { list.clone() }, list];
        let columns = columns.iter().zip(found.columns());
        let columns: Vec<Vec<Value>> = columns.map(|(ty, column)| from_arrow(ty, column)).collect();
        for (i, rows) in expected.into_iter().enumerate() {
            let listed = |of: &dyn Fn(&Row) -> i64| {
                Value::Array(rows.iter().map(|row| int(of(row))).collect())
            };
            let second = if by_both { int(rows[0].1) } else { listed(&|row| row.1) };
            prop_assert_eq!(&columns[0][i], &rows[0].0.map_or(Value::NA, int));
            prop_assert_eq!(&columns[1][i], &second);
            prop_assert_eq!(&columns[2][i], &listed(&|row| row.2));
        }
    }
}

/// The input is asked for batches of 250 rows, whatever the size that the session has. Only the lists that are
/// in two of those are copied, which are the third and the eighth.
#[test]
fn lists_share_the_memory_of_the_rows_they_are_made_of() {
    let rows: Vec<Row> = (0..1000).map(|i| (Some(i / 100), 0, i)).collect();
    let (schema, parts) = batches(&rows);
    let rows = concat_batches(&schema, &parts).unwrap();
    let scan = MemorySourceConfig::try_new_exec(&[vec![rows.clone()]], schema, None).unwrap();
    let ranges = RangesExec::try_new(scan, vec![0], vec![]).unwrap();
    let pack = PackExec::try_new(Arc::new(ranges), vec![0], 250).unwrap();
    let config = SessionConfig::new().with_batch_size(10);
    let context = SessionContext::new_with_config(config).task_ctx();
    let found = block_on(collect(Arc::new(pack), context)).unwrap();
    let stored = rows.column(2).as_primitive::<Int64Type>().values();
    let mut copied = Vec::new();
    for batch in &found {
        let keys = batch.column(0).as_primitive::<Int64Type>().values();
        for (key, list) in keys.iter().zip(batch.column(2).as_list::<i32>().iter()) {
            let list = list.unwrap();
            let start = list.as_primitive::<Int64Type>().values().as_ptr();
            if !stored.as_ptr_range().contains(&start) {
                copied.push(*key);
            }
        }
    }
    assert_eq!(copied, [2, 7]);
}

/// The lists are in the ranges that the rows were in if those are of the key, and another process has the
/// same operator.
#[test]
fn lists_keep_the_ranges_of_the_key_and_can_be_sent() {
    let fields = ["a", "b", "c"].map(|name| Field::new(name, DataType::Int64, name == "c"));
    let schema = Arc::new(Schema::new(fields.to_vec()));
    let ranges = |key: Vec<usize>| -> Arc<dyn ExecutionPlan> {
        let input = Arc::new(EmptyExec::new(Arc::clone(&schema)));
        let cuts = vec![vec![ScalarValue::from(3_i64)]];
        Arc::new(RangesExec::try_new(input, key, cuts).unwrap())
    };
    let pack = |input, key| PackExec::try_new(input, key, 7).unwrap();
    let input = ranges(vec![1, 0]);
    let lists = pack(Arc::clone(&input), vec![1, 0]);
    assert_eq!(
        lists.properties().output_partitioning(),
        input.output_partitioning()
    );
    let is_null = lists
        .schema()
        .fields()
        .iter()
        .map(|field| field.is_nullable())
        .collect::<Vec<_>>();
    assert_eq!(is_null, [false, false, true]);
    let other = pack(input, vec![0]);
    let unknown = Partitioning::UnknownPartitioning(2);
    assert_eq!(
        other.properties().output_partitioning().to_string(),
        unknown.to_string()
    );
    assert!(PackExec::try_new(ranges(vec![0]), vec![], 7).is_err());

    let lists: Arc<dyn ExecutionPlan> = Arc::new(lists);
    let sent = physical_plan_to_bytes_with_extension_codec(Arc::clone(&lists), &Codec).unwrap();
    let context = SessionContext::new().task_ctx();
    let found = physical_plan_from_bytes_with_extension_codec(&sent, &context, &Codec).unwrap();
    let written = |plan: &Arc<dyn ExecutionPlan>| {
        let size = plan.downcast_ref::<PackExec>().unwrap().batch_size();
        let shown = DisplayableExecutionPlan::new(plan.as_ref())
            .indent(true)
            .to_string();
        (shown, size, plan.schema())
    };
    assert_eq!(written(&found), written(&lists));
}
