//! One generic law suite, over every leaf of the registry under every stack of combinators.
//!
//! Floats are small multiples of 1/4, so sums are exact and results can be compared with `==`.

use std::sync::Arc;

use arrow::array::{ArrayRef, UInt64Array};
use arrow::datatypes::DataType;
use proptest::prelude::*;

use crate::aggregators::{
    AggError, Aggregator, Scalars, WeightType, each, over, registry, resolve,
};
use crate::testing::{Choices, generated, values};
use crate::types::{HailType, Value, from_arrow, to_arrow};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Combinator {
    Over,
    Each,
}
use Combinator::{Each, Over};

const STACKS: [&[Combinator]; 7] = [
    &[],
    &[Over],
    &[Each],
    &[Each, Over],
    &[Over, Each],
    &[Over, Over],
    &[Each, Each],
];

/// Arguments, and a weight if the case has them. Under a stack of `n` combinators each is `n` lists
/// deep.
#[derive(Clone, Debug)]
struct Row {
    args: Vec<Value>,
    weight: Option<Value>,
}

#[derive(Clone, Debug)]
struct Case {
    leaf: Arc<dyn Aggregator>,
    stack: &'static [Combinator],
    weight: Option<WeightType>,
    rows: Vec<Row>,
}

impl Case {
    fn aggregator(&self) -> Arc<dyn Aggregator> {
        self.stack.iter().rev().fold(
            Arc::clone(&self.leaf),
            |inner, combinator| match combinator {
                Over => over(inner),
                Each => each(inner),
            },
        )
    }

    fn update(&self, state: &mut State, rows: &[Row], groups: &[usize]) {
        let args: Vec<ArrayRef> = (0..self.leaf.signature().args.len())
            .map(|i| {
                let column: Vec<Value> = rows.iter().map(|row| row.args[i].clone()).collect();
                to_arrow(&state.aggregator.signature().args[i], &column)
            })
            .collect();
        let weights = self.weight.map(|ty| {
            let column: Vec<Value> = rows
                .iter()
                .map(|row| row.weight.clone().expect("a weighted case"))
                .collect();
            weights_to_arrow(ty, self.stack.len(), &column)
        });
        state
            .state
            .update(&args, groups, weights.as_ref(), state.num_groups)
            .unwrap();
    }

    /// The results of several groups.
    fn run(&self, rows: &[Row], groups: &[usize], num_groups: usize) -> Vec<Value> {
        let mut state = State::new(self.aggregator(), num_groups);
        self.update(&mut state, rows, groups);
        state.finish()
    }

    fn reduce(&self, rows: &[Row]) -> Value {
        self.run(rows, &vec![0; rows.len()], 1).remove(0)
    }
}

struct State {
    aggregator: Arc<dyn Aggregator>,
    state: Box<dyn crate::aggregators::GroupedState>,
    num_groups: usize,
}

impl State {
    fn new(aggregator: Arc<dyn Aggregator>, num_groups: usize) -> State {
        State {
            state: aggregator.state(),
            aggregator,
            num_groups,
        }
    }

    fn finish(mut self) -> Vec<Value> {
        let array = self.state.finish(self.num_groups);
        from_arrow(&self.aggregator.signature().result, array.as_ref())
    }
}

/// The Hail type that holds a weight, whose Arrow type is the weight's except for a natural number.
fn weight_type(ty: WeightType) -> HailType {
    match ty {
        WeightType::Bool => HailType::Bool,
        WeightType::Natural | WeightType::Integer => HailType::Int64,
        WeightType::Real => HailType::Float64,
    }
}

fn weights_to_arrow(ty: WeightType, depth: usize, column: &[Value]) -> ArrayRef {
    let mut hail = weight_type(ty);
    let mut arrow = ty.arrow();
    for _ in 0..depth {
        hail = HailType::array(hail);
        arrow = DataType::new_list(arrow, true);
    }
    arrow::compute::cast(&to_arrow(&hail, column), &arrow).unwrap()
}

fn weight(choices: &mut Choices, ty: WeightType) -> Value {
    if choices.one_in(8) {
        return Value::NA;
    }
    let small = i64::try_from(choices.below(4)).unwrap();
    match ty {
        WeightType::Bool => Value::Bool(small % 2 == 0),
        WeightType::Natural => Value::Int64(small),
        WeightType::Integer => Value::Int64(small - 2),
        WeightType::Real => Value::Float64(f64::from(i32::try_from(small).unwrap()) / 2.0),
    }
}

fn row(choices: &mut Choices, case: &Case, depth: usize) -> Row {
    if depth == 0 {
        return Row {
            args: case
                .leaf
                .signature()
                .args
                .iter()
                .map(|ty| values::exact_value(choices, ty))
                .collect(),
            weight: case.weight.map(|ty| weight(choices, ty)),
        };
    }
    let elements: Vec<Row> = (0..choices.below(4))
        .map(|_| row(choices, case, depth - 1))
        .collect();
    let mut list = |column: Vec<Value>| {
        if choices.one_in(10) {
            Value::NA
        } else {
            Value::Array(column)
        }
    };
    Row {
        args: (0..case.leaf.signature().args.len())
            .map(|i| list(elements.iter().map(|row| row.args[i].clone()).collect()))
            .collect(),
        weight: case.weight.map(|_| {
            list(
                elements
                    .iter()
                    .map(|row| row.weight.clone().unwrap())
                    .collect(),
            )
        }),
    }
}

fn leaf(choices: &mut Choices) -> Arc<dyn Aggregator> {
    let mut leaves = Vec::new();
    for (name, _) in registry() {
        leaves.extend(resolve(name, &[]));
        for ty in [
            HailType::Int32,
            HailType::Int64,
            HailType::Float32,
            HailType::Float64,
        ] {
            leaves.extend(resolve(name, &[ty]));
        }
    }
    Arc::clone(choices.pick(&leaves))
}

fn case(choices: &mut Choices) -> Case {
    let leaf = leaf(choices);
    let mut weights: Vec<Option<WeightType>> = [
        WeightType::Bool,
        WeightType::Natural,
        WeightType::Integer,
        WeightType::Real,
    ]
    .into_iter()
    .filter(|ty| leaf.properties().scalars.accepts(*ty))
    .map(Some)
    .collect();
    if !leaf.signature().args.is_empty() {
        weights.push(None);
    }
    let mut case = Case {
        leaf,
        stack: choices.pick(&STACKS),
        weight: *choices.pick(&weights),
        rows: vec![],
    };
    case.rows = (0..choices.below(7))
        .map(|_| row(choices, &case, case.stack.len()))
        .collect();
    case
}

/// What a stack of combinators means: `over` replaces a row by one row per element, and `each`
/// reduces the elements at each position by themselves.
fn reference(case: &Case, stack: &[Combinator], rows: &[Row]) -> Value {
    let Some((outer, inner)) = stack.split_first() else {
        let leaf = Case {
            stack: &[],
            ..case.clone()
        };
        return leaf.reduce(rows);
    };
    let elements: Vec<Vec<Row>> = rows
        .iter()
        .filter_map(|row| {
            let mut lists = Vec::new();
            for list in row.args.iter().chain(&row.weight) {
                let Value::Array(items) = list else {
                    return None;
                };
                lists.push(items);
            }
            let element = |i: usize| {
                let mut column: Vec<Value> = lists.iter().map(|items| items[i].clone()).collect();
                Row {
                    weight: row.weight.as_ref().and_then(|_| column.pop()),
                    args: column,
                }
            };
            Some((0..lists[0].len()).map(element).collect())
        })
        .collect();
    match outer {
        Over => reference(case, inner, &elements.concat()),
        Each => {
            let longest = elements.iter().map(Vec::len).max().unwrap_or(0);
            let at = |i| -> Vec<Row> {
                elements
                    .iter()
                    .filter_map(|row| row.get(i).cloned())
                    .collect()
            };
            Value::Array(
                (0..longest)
                    .map(|i| reference(case, inner, &at(i)))
                    .collect(),
            )
        }
    }
}

/// The same rows with a weight of `a` in every place, computed from the row's own weight.
fn reweighted(rows: &[Row], f: &dyn Fn(&Value) -> Value) -> Vec<Row> {
    fn apply(value: &Value, f: &dyn Fn(&Value) -> Value) -> Value {
        match value {
            Value::Array(items) => Value::Array(items.iter().map(|item| apply(item, f)).collect()),
            other => f(other),
        }
    }
    rows.iter()
        .map(|row| Row {
            weight: row.weight.as_ref().map(|weight| apply(weight, f)),
            ..row.clone()
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1500))]

    #[test]
    fn combinators_equal_the_leaf_on_expanded_input(case in generated(150, case)) {
        prop_assert_eq!(case.reduce(&case.rows), reference(&case, case.stack, &case.rows));
    }

    #[test]
    fn batches_and_merged_states_give_what_one_update_gives(
        (case, groups, parts) in generated(170, |c| {
            let case = case(c);
            let groups: Vec<usize> = case.rows.iter().map(|_| c.below(3)).collect();
            let parts: Vec<usize> = case.rows.iter().map(|_| c.below(3)).collect();
            (case, groups, parts)
        })
    ) {
        let expected = case.run(&case.rows, &groups, 4);

        let mut one_by_one = State::new(case.aggregator(), 4);
        for (row, group) in case.rows.iter().zip(&groups) {
            case.update(&mut one_by_one, std::slice::from_ref(row), &[*group]);
        }
        prop_assert_eq!(one_by_one.finish(), expected.clone());

        // Each part holds every group, and the merge puts them into other groups.
        let mut merged = State::new(case.aggregator(), 5);
        for part in 0..3 {
            let mut state = State::new(case.aggregator(), 4);
            for ((row, group), of) in case.rows.iter().zip(&groups).zip(&parts) {
                if *of == part {
                    case.update(&mut state, std::slice::from_ref(row), &[*group]);
                }
            }
            let partial = state.state.partial(4);
            for (ty, column) in state.aggregator.signature().state.iter().zip(&partial) {
                prop_assert_eq!(column.data_type(), &ty.arrow());
            }
            merged.state.merge(&partial, &[4, 3, 2, 1], 5).unwrap();
        }
        let mut merged = merged.finish();
        merged.reverse();
        merged.pop();
        prop_assert_eq!(merged, expected);
    }

    #[test]
    fn a_group_depends_on_its_own_rows_only(
        (case, groups) in generated(170, |c| {
            let case = case(c);
            let groups: Vec<usize> = case.rows.iter().map(|_| c.below(3)).collect();
            (case, groups)
        })
    ) {
        for (group, result) in case.run(&case.rows, &groups, 3).into_iter().enumerate() {
            let own: Vec<Row> = case
                .rows
                .iter()
                .zip(&groups)
                .filter(|(_, of)| **of == group)
                .map(|(row, _)| row.clone())
                .collect();
            prop_assert_eq!(result, case.reduce(&own));
        }
    }

    #[test]
    fn a_commutative_aggregator_ignores_order(case in generated(150, case)) {
        if case.aggregator().properties().commutative {
            let mut rows = case.rows.clone();
            rows.reverse();
            prop_assert_eq!(case.reduce(&rows), case.reduce(&case.rows));
        }
    }

    #[test]
    fn weights_obey_the_scaling_laws(
        (case, a, b) in generated(150, |c| (case(c), c.below(4), c.below(4)))
    ) {
        let Some(ty) = case.weight else { return Ok(()) };
        if ty == WeightType::Bool {
            return Ok(());
        }
        let scale = |n: usize| {
            let n = i64::try_from(n).unwrap();
            reweighted(&case.rows, &|weight| match weight {
                Value::Int64(w) => Value::Int64(w * n),
                Value::Float64(w) => Value::Float64(w * f64::from(i32::try_from(n).unwrap())),
                other => other.clone(),
            })
        };
        // (a + b)·m = a·m ⊕ b·m, and a·(b·m) as b·m merged a times.
        prop_assert_eq!(case.reduce(&scale(a + b)), case.reduce(&[scale(a), scale(b)].concat()));
        let mut repeated = State::new(case.aggregator(), 1);
        for _ in 0..a {
            let mut state = State::new(case.aggregator(), 1);
            case.update(&mut state, &scale(b), &vec![0; case.rows.len()]);
            repeated.state.merge(&state.state.partial(1), &[0], 1).unwrap();
        }
        let repeated = repeated.finish().remove(0);
        let product = case.reduce(&scale(a * b));
        // Merging no states cannot know how long a list was.
        if a > 0 {
            prop_assert_eq!(repeated, product);
        }
    }

    #[test]
    fn a_weight_of_one_changes_nothing_and_of_zero_removes_the_row(case in generated(150, case)) {
        let Some(ty) = case.weight else { return Ok(()) };
        if case.stack.is_empty() {
            let constant = |n: i64| {
                reweighted(&case.rows, &|_| match ty {
                    WeightType::Bool => Value::Bool(n == 1),
                    WeightType::Natural | WeightType::Integer => Value::Int64(n),
                    WeightType::Real => Value::Float64(f64::from(i32::try_from(n).unwrap())),
                })
            };
            let unweighted = Case { weight: None, ..case.clone() };
            prop_assert_eq!(case.reduce(&constant(1)), unweighted.reduce(&case.rows));
            prop_assert_eq!(case.reduce(&constant(0)), case.leaf.empty());
        }
    }

    #[test]
    fn a_skipped_value_changes_no_state(case in generated(150, case)) {
        if case.stack.is_empty() && case.leaf.signature().args.len() == 1 {
            for value in case.leaf.properties().skips {
                let mut rows = case.rows.clone();
                rows.push(Row {
                    args: vec![value],
                    weight: case.weight.map(|_| Value::NA),
                });
                let skipped = Case { weight: None, ..case.clone() };
                prop_assert_eq!(skipped.reduce(&rows), skipped.reduce(&case.rows));
            }
        }
    }
}

#[test]
fn empty_is_the_result_of_a_state_that_was_never_updated() {
    for (name, _) in registry() {
        for args in [vec![], vec![HailType::Int32], vec![HailType::Float64]] {
            let Some(leaf) = resolve(name, &args) else {
                continue;
            };
            for aggregator in [Arc::clone(&leaf), over(Arc::clone(&leaf)), each(leaf)] {
                let empty = vec![aggregator.empty()];
                assert_eq!(State::new(aggregator, 1).finish(), empty, "{name}");
            }
        }
    }
}

/// Reduce one column with a leaf.
fn reduce(name: &str, ty: &HailType, column: &[Value]) -> Value {
    let mut state = State::new(resolve(name, std::slice::from_ref(ty)).unwrap(), 1);
    state
        .state
        .update(&[to_arrow(ty, column)], &vec![0; column.len()], None, 1)
        .unwrap();
    state.finish().remove(0)
}

#[test]
fn each_leaf_computes_its_formula() {
    let ints = [Value::Int32(3), Value::NA, Value::Int32(4)];
    assert_eq!(reduce("sum", &HailType::Int32, &ints), Value::Int64(7));
    assert_eq!(reduce("mean", &HailType::Int32, &ints), Value::Float64(3.5));
    let floats = [Value::Float64(0.5), Value::Float64(1.25), Value::NA];
    assert_eq!(
        reduce("sum", &HailType::Float64, &floats),
        Value::Float64(1.75)
    );
    assert_eq!(
        reduce("mean", &HailType::Float64, &floats),
        Value::Float64(0.875)
    );
    let missing = [Value::NA];
    assert_eq!(reduce("sum", &HailType::Int32, &missing), Value::Int64(0));
    assert_eq!(
        reduce("mean", &HailType::Int32, &missing),
        Value::Float64(f64::NAN)
    );
    // Wraps, as in Hail 2.
    let large = [Value::Int64(i64::MAX), Value::Int64(1)];
    assert_eq!(
        reduce("sum", &HailType::Int64, &large),
        Value::Int64(i64::MIN)
    );

    let mut count = State::new(resolve("count", &[]).unwrap(), 3);
    count.state.update(&[], &[0, 2, 0], None, 3).unwrap();
    assert_eq!(count.finish(), [2, 0, 1].map(Value::Int64).to_vec());
}

#[test]
fn scalars_decide_which_weights_are_accepted() {
    let accepted = |scalars: Scalars| {
        [
            WeightType::Bool,
            WeightType::Natural,
            WeightType::Integer,
            WeightType::Real,
        ]
        .map(|weight| scalars.accepts(weight))
    };
    let none = Scalars {
        natural: false,
        boolean: false,
        integer: false,
        real: false,
    };
    assert_eq!(accepted(none), [true, false, false, false]);
    // `min` accepts a measure, and rejects a difference array.
    let idempotent = Scalars {
        boolean: true,
        ..none
    };
    assert_eq!(accepted(idempotent), [true, true, false, true]);

    let mut count = resolve("count", &[]).unwrap().state();
    let real = to_arrow(&HailType::Float64, &[Value::Float64(0.5)]);
    assert_eq!(
        count.update(&[], &[0], Some(&real), 1),
        Err(AggError::WeightNotAccepted(DataType::Float64))
    );
}

#[test]
fn lists_on_one_row_have_to_agree_on_their_length() {
    let sum = over(resolve("sum", &[HailType::Int32]).unwrap());
    let ints = HailType::array(HailType::Int32);
    let values = to_arrow(&ints, &[Value::Array(vec![Value::Int32(1); 2])]);
    let weights = to_arrow(
        &HailType::array(HailType::Bool),
        &[Value::Array(vec![Value::Bool(true); 3])],
    );
    assert_eq!(
        sum.state().update(&[values], &[0], Some(&weights), 1),
        Err(AggError::LengthsDiffer(2, 3))
    );
}

#[test]
fn a_count_along_a_list_needs_the_list_or_its_length() {
    let count = resolve("count", &[]).unwrap();
    assert_eq!(
        over(Arc::clone(&count)).state().update(&[], &[0], None, 1),
        Err(AggError::NoList)
    );
    // Counting along a list is the leaf, weighted by the length of the list.
    let mut state = count.state();
    let lengths: ArrayRef = Arc::new(UInt64Array::from(vec![3, 2]));
    state.update(&[], &[0, 0], Some(&lengths), 1).unwrap();
    let total = state.finish(1);
    assert_eq!(
        from_arrow(&HailType::Int64, total.as_ref()),
        [Value::Int64(5)]
    );
}
