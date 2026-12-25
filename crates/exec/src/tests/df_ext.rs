//! Each aggregator, run through a plan in either form, gives what its own state gives.

use std::sync::Arc;

use arrow::array::{ArrayRef, RecordBatch};
use arrow::datatypes::{Field, Schema};
use datafusion::catalog::MemTable;
use datafusion::logical_expr::Expr as DfExpr;
use datafusion::prelude::{SessionConfig, SessionContext};
use datafusion_proto::physical_plan::PhysicalExtensionCodec;
use hail_core::aggregators::{Aggregator, Groups, each, over, registry, resolve};
use hail_core::testing::values::exact_value;
use hail_core::testing::{Choices, generated};
use hail_core::types::{HailType, Value, from_arrow, to_arrow};
use proptest::prelude::*;

use crate::df_ext::{Codec, aggregate_udf, in_row_udf};
use crate::primitives::column;

/// An aggregator of the registry with arguments it takes, over rows that hold lists of one length.
#[derive(Debug)]
struct Case {
    name: String,
    aggregator: Arc<dyn Aggregator>,
    weighted: bool,
    types: Vec<HailType>,
    rows: Vec<Vec<Value>>,
}

fn case(choices: &mut Choices) -> Case {
    let (name, _) = *choices.pick(registry());
    let numbers = [
        HailType::Int32,
        HailType::Int64,
        HailType::Float32,
        HailType::Float64,
    ];
    let args = match resolve(name, &[]) {
        Some(_) => vec![],
        None => vec![choices.pick(&numbers).clone()],
    };
    let leaf = resolve(name, &args).expect("it takes a number");
    // Without an argument, only a weight says how many rows there are.
    let weighted = args.is_empty() || choices.below(2) == 1;
    let mut types = args;
    types.extend(weighted.then_some(HailType::Bool));

    let combinator = choices.below(3);
    let (name, aggregator) = match combinator {
        0 => (name.into(), leaf),
        1 => (format!("over({name})"), over(leaf)),
        _ => (format!("each({name})"), each(leaf)),
    };
    let count = choices.below(8);
    let mut row = || {
        let length = choices.below(4);
        let mut value = |ty| match combinator {
            0 => exact_value(choices, ty),
            _ => Value::Array((0..length).map(|_| exact_value(choices, ty)).collect()),
        };
        types.iter().map(&mut value).collect()
    };
    let rows = (0..count).map(|_| row()).collect();
    if combinator > 0 {
        types = types.into_iter().map(HailType::array).collect();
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
