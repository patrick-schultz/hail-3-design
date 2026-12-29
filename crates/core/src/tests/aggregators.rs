//! One generic law suite, over every leaf of the registry under every stack of combinators.
//!
//! Floats are small multiples of 1/4, so sums are exact and results can be compared with `==`.

use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, BooleanArray, ListArray, UInt64Array};
use arrow::buffer::OffsetBuffer;
use arrow::compute::nullif;
use arrow::datatypes::{DataType, Field};
use proptest::prelude::*;

use crate::aggregators::{
    AggError, Aggregator, Groups, Scalars, WeightType, at, each, over, registry, resolve, scatter,
    tile_of_dot, tile_of_first,
};
use crate::testing::{Choices, generated, values};
use crate::types::{HailType, Value, call, from_arrow, to_arrow};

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
            .update(
                &args,
                Groups::Explicit(groups),
                weights.as_ref(),
                state.num_groups,
            )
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
            HailType::Call,
        ] {
            leaves.extend(resolve(name, std::slice::from_ref(&ty)));
            leaves.extend(resolve(name, &[ty.clone(), ty]));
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
            let mut parts: Vec<usize> = case.rows.iter().map(|_| c.below(3)).collect();
            if !case.leaf.properties().commutative {
                parts.sort_unstable();
            }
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
            merged.state.merge(&partial, Groups::Explicit(&[4, 3, 2, 1]), 5).unwrap();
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
            repeated.state.merge(&state.state.partial(1), Groups::Explicit(&[0]), 1).unwrap();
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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    /// As if there were a list on each row with the elements at their places, and with nothing elsewhere.
    #[test]
    fn a_scatter_reduces_what_is_sent_to_each_place(
        (case, places, counts, groups, split) in generated(260, |c| {
            let mut case = case(c);
            case.stack = &[Over];
            case.rows = (0..c.below(6)).map(|_| row(c, &case, 1)).collect();
            let counts: Vec<usize> = case.rows.iter().map(|_| 1 + c.below(4)).collect();
            let places = case.rows.iter().zip(&counts).map(|(row, count)| {
                let lists = row.args.iter().chain(&row.weight);
                let mut lengths = lists.filter_map(|list| match list {
                    Value::Array(list) => Some(list.len()),
                    _ => None,
                });
                let place = |c: &mut Choices| match c.one_in(5) {
                    true => Value::NA,
                    false => Value::Int64(i64::try_from(c.below(*count)).unwrap()),
                };
                let length = lengths.next().unwrap_or(0);
                Value::Array((0..length).map(|_| place(c)).collect())
            });
            let places: Vec<Value> = places.collect();
            let groups: Vec<usize> = case.rows.iter().map(|_| c.below(2)).collect();
            let split = c.below(case.rows.len() + 1);
            (case, places, counts, groups, split)
        })
    ) {
        let aggregator = scatter(Arc::clone(&case.leaf));
        let longs = HailType::array(HailType::Int64);
        let send = |state: &mut State, from: usize, to: usize| {
            let rows = &case.rows[from..to];
            let mut args = vec![to_arrow(&longs, &places[from..to])];
            let counts = counts[from..to].iter().map(|count| Value::Int64(i64::try_from(*count).unwrap()));
            args.push(to_arrow(&HailType::Int64, &counts.collect::<Vec<_>>()));
            for (i, ty) in aggregator.signature().args[2..].iter().enumerate() {
                let column: Vec<Value> = rows.iter().map(|row| row.args[i].clone()).collect();
                args.push(to_arrow(ty, &column));
            }
            let weights = case.weight.map(|ty| {
                let column: Vec<Value> = rows.iter().map(|row| row.weight.clone().unwrap()).collect();
                weights_to_arrow(ty, 1, &column)
            });
            let groups = Groups::Explicit(&groups[from..to]);
            state.state.update(&args, groups, weights.as_ref(), 2).unwrap();
        };
        let mut state = State::new(Arc::clone(&aggregator), 2);
        send(&mut state, 0, split);
        let mut other = State::new(Arc::clone(&aggregator), 2);
        send(&mut other, split, case.rows.len());
        let sent = other.state.partial(2);
        state.state.merge(&sent, Groups::Explicit(&[0, 1]), 2).unwrap();

        let of_group = |group: usize| {
            let rows = || (0..case.rows.len()).filter(|&row| groups[row] == group);
            let longest = rows().map(|row| counts[row]).max().unwrap_or(0);
            let at = |place: usize| {
                let mut elements = Vec::new();
                for row in rows() {
                    let Row { args, weight } = &case.rows[row];
                    let lists: Option<Vec<&Vec<Value>>> = [&places[row]].into_iter().chain(args)
                        .chain(weight)
                        .map(|list| match list {
                            Value::Array(list) => Some(list),
                            _ => None,
                        })
                        .collect();
                    let Some(lists) = lists else { continue };
                    for i in 0..lists[0].len() {
                        if lists[0][i] == Value::Int64(i64::try_from(place).unwrap()) {
                            elements.push(Row {
                                args: lists[1..=args.len()].iter().map(|list| list[i].clone()).collect(),
                                weight: weight.as_ref().map(|_| lists[args.len() + 1][i].clone()),
                            });
                        }
                    }
                }
                let leaf = Case { stack: &[], ..case.clone() };
                leaf.reduce(&elements)
            };
            Value::Array((0..longest).map(at).collect())
        };
        prop_assert_eq!(state.finish(), vec![of_group(0), of_group(1)]);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn a_value_at_a_place_is_a_scatter_of_a_list_of_one(
        (case, places, groups, split) in generated(200, |c| {
            let mut case = case(c);
            case.stack = &[];
            case.rows = (0..c.below(6)).map(|_| row(c, &case, 0)).collect();
            // How many places there are, and one of them.
            let place = |c: &mut Choices| {
                let count = 1 + c.below(4);
                [c.below(count), count]
            };
            let places: Vec<[usize; 2]> = case.rows.iter().map(|_| place(c)).collect();
            let groups: Vec<usize> = case.rows.iter().map(|_| c.below(2)).collect();
            let split = c.below(case.rows.len() + 1);
            (case, places, groups, split)
        })
    ) {
        let results = [at, scatter].map(|combine| {
            let aggregator = combine(Arc::clone(&case.leaf));
            let is_list = aggregator.signature().args[0] != HailType::Int64;
            let send = |state: &mut State, range: std::ops::Range<usize>| {
                let one = |value: Value| if is_list { Value::Array(vec![value]) } else { value };
                let number = |of: usize| Value::Int64(i64::try_from(of).unwrap());
                let rows = &case.rows[range.clone()];
                let places = &places[range.clone()];
                let sent: Vec<Value> = places.iter().map(|[at, _]| one(number(*at))).collect();
                let counts: Vec<Value> = places.iter().map(|[_, count]| number(*count)).collect();
                let types = &aggregator.signature().args;
                let mut args = vec![to_arrow(&types[0], &sent), to_arrow(&types[1], &counts)];
                for (i, ty) in types[2..].iter().enumerate() {
                    let column: Vec<_> = rows.iter().map(|row| one(row.args[i].clone())).collect();
                    args.push(to_arrow(ty, &column));
                }
                let weights = case.weight.map(|ty| {
                    let column = rows.iter().map(|row| one(row.weight.clone().unwrap()));
                    weights_to_arrow(ty, usize::from(is_list), &column.collect::<Vec<_>>())
                });
                let groups = Groups::Explicit(&groups[range]);
                state.state.update(&args, groups, weights.as_ref(), 2).unwrap();
            };
            let mut state = State::new(Arc::clone(&aggregator), 2);
            send(&mut state, 0..split);
            let mut other = State::new(Arc::clone(&aggregator), 2);
            send(&mut other, split..case.rows.len());
            let sent = other.state.partial(2);
            state.state.merge(&sent, Groups::Explicit(&[0, 1]), 2).unwrap();
            state.finish()
        });
        prop_assert_eq!(&results[0], &results[1]);
    }
}

/// Lists long enough for every part of the vector loops, with the group of each.
#[derive(Clone, Debug)]
struct LongCase {
    leaf: Arc<dyn Aggregator>,
    weight: Option<WeightType>,
    /// The value and the weight of each element. A leaf with no arguments ignores the value.
    lists: Vec<Vec<(Value, Value)>>,
    groups: Vec<usize>,
}

fn long_case(choices: &mut Choices) -> LongCase {
    let Case { leaf, weight, .. } = case(choices);
    let arg = leaf.signature().args.first().cloned();
    let lists = (0..=choices.below(4))
        .map(|_| {
            let length = *choices.pick(&[200, 0, 1, 15, 16, 17, 63, 64, 65, 128, 130]);
            // A whole block with nothing missing, or nothing kept, takes a path of its own.
            let missing = *choices.pick(&[None, Some(true), Some(false)]);
            (0..length)
                .map(|i| {
                    let scale = weight.map_or(Value::NA, |ty| self::weight(choices, ty));
                    let counts = weight.is_none() || factor(&scale) != 0.0;
                    let value = match &arg {
                        None => Value::NA,
                        // What a weight of 0 leaves out can be anything.
                        Some(HailType::Float64) if !counts => Value::Float64(f64::NAN),
                        Some(HailType::Float32) if !counts => Value::Float32(f32::INFINITY),
                        Some(ty) => values::exact_value(choices, ty),
                    };
                    match (missing, &arg) {
                        (Some(true), Some(_)) if i >= 64 => (Value::NA, scale),
                        (Some(false), Some(ty)) if value == Value::NA => (one(ty), scale),
                        _ => (value, scale),
                    }
                })
                .collect()
        })
        .collect::<Vec<Vec<_>>>();
    LongCase {
        groups: lists.iter().map(|_| choices.below(2)).collect(),
        leaf,
        weight,
        lists,
    }
}

fn one(ty: &HailType) -> Value {
    match ty {
        HailType::Int32 => Value::Int32(1),
        HailType::Int64 => Value::Int64(1),
        HailType::Float32 => Value::Float32(1.0),
        HailType::Bool => Value::Bool(true),
        HailType::Call => Value::Call(call::pack(&[1], false).expect("it is small")),
        _ => Value::Float64(1.0),
    }
}

/// A small number, or 0 for `NA` and false.
#[expect(clippy::cast_precision_loss, reason = "the integers are small")]
fn factor(value: &Value) -> f64 {
    match value {
        Value::Bool(value) => f64::from(u8::from(*value)),
        Value::Int32(value) => f64::from(*value),
        Value::Int64(value) => *value as f64,
        Value::Float32(value) => f64::from(*value),
        Value::Float64(value) => *value,
        _ => 0.0,
    }
}

impl LongCase {
    /// The result over some elements, by the definition of each leaf.
    #[expect(clippy::cast_possible_truncation, reason = "the sums are small")]
    fn formula<'a>(&self, elements: impl Iterator<Item = &'a (Value, Value)>) -> Value {
        if !self.leaf.properties().commutative {
            let mut counted =
                elements.filter(|(_, weight)| self.weight.map_or(1.0, |_| factor(weight)) != 0.0);
            return counted.next().map_or(Value::NA, |(value, _)| value.clone());
        }
        if self.leaf.signature().args == [HailType::Call] {
            let mut counts: Vec<i64> = vec![];
            for (value, weight) in elements {
                let weight = self.weight.map_or(1.0, |_| factor(weight));
                if let (Value::Call(call), true) = (value, weight != 0.0) {
                    for allele in call::unpack(*call).expect("it was packed").0 {
                        let allele = allele as usize;
                        counts.resize(counts.len().max(allele + 1), 0);
                        counts[allele] += weight as i64;
                    }
                }
            }
            return Value::Array(counts.into_iter().map(Value::Int64).collect());
        }
        // `dot` is given the value twice.
        let term = |value| match self.leaf.signature().args.len() {
            0 => 1.0,
            1 => factor(value),
            _ => factor(value) * factor(value),
        };
        let is_count = self.leaf.signature().args.is_empty();
        let (mut sum, mut weights) = (0.0, 0.0);
        for (value, weight) in elements {
            let weight = self.weight.map_or(1.0, |_| factor(weight));
            if weight != 0.0 && (is_count || *value != Value::NA) {
                sum += term(value) * weight;
                weights += weight;
            }
        }
        match (&self.leaf.signature().result, self.leaf.empty()) {
            (HailType::Int64, _) => Value::Int64(sum as i64),
            (_, Value::Float64(empty)) if empty.is_nan() => Value::Float64(sum / weights),
            _ => Value::Float64(sum),
        }
    }

    /// The columns under one combinator. Each begins inside its buffers, at a place of its own, and
    /// has a number under each `NA`.
    fn columns(&self) -> (Vec<ArrayRef>, Option<ArrayRef>) {
        let column = |before: usize,
                      ty: &HailType,
                      arrow: &DataType,
                      value: &dyn Fn(&(Value, Value)) -> &Value| {
            let first = vec![Value::NA; before];
            let lists = self.lists.iter();
            let lists = lists.map(|list| list.iter().map(|pair| value(pair).clone()).collect());
            let lists: Vec<Vec<Value>> = [first].into_iter().chain(lists).collect();
            let elements = lists.concat();
            let filled: Vec<Value> = elements
                .iter()
                .map(|value| {
                    if *value == Value::NA {
                        one(ty)
                    } else {
                        value.clone()
                    }
                })
                .collect();
            let is_na = BooleanArray::from_iter(elements.iter().map(|v| Some(*v == Value::NA)));
            let filled = arrow::compute::cast(&to_arrow(ty, &filled), arrow).unwrap();
            let list = ListArray::new(
                Arc::new(Field::new_list_field(arrow.clone(), true)),
                OffsetBuffer::from_lengths(lists.iter().map(Vec::len)),
                nullif(&filled, &is_na).unwrap(),
                None,
            );
            Arc::new(list.slice(1, self.lists.len())) as ArrayRef
        };
        let args = self.leaf.signature().args.iter();
        (
            args.map(|ty| column(3, ty, &ty.arrow(), &|(value, _)| value))
                .collect(),
            self.weight
                .map(|ty| column(70, &weight_type(ty), &ty.arrow(), &|(_, weight)| weight)),
        )
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn long_lists_give_the_formula_of_the_leaf(case in generated(4000, long_case)) {
        let elements_of = |group: usize| {
            let lists = case.lists.iter().zip(&case.groups);
            lists.filter(move |(_, of)| **of == group).map(|(list, _)| list)
        };
        let (args, weights) = case.columns();
        if args.is_empty() && weights.is_none() {
            return Ok(());
        }

        let mut along = State::new(over(Arc::clone(&case.leaf)), 2);
        along.state.update(&args, Groups::Explicit(&case.groups), weights.as_ref(), 2).unwrap();
        let expected = [0, 1].map(|group| case.formula(elements_of(group).flatten()));
        prop_assert_eq!(along.finish(), expected.to_vec());

        let mut across = State::new(each(Arc::clone(&case.leaf)), 2);
        across.state.update(&args, Groups::Explicit(&case.groups), weights.as_ref(), 2).unwrap();
        let expected = [0, 1].map(|group| {
            let longest = elements_of(group).map(Vec::len).max().unwrap_or(0);
            let at = |i| case.formula(elements_of(group).filter_map(move |list| list.get(i)));
            Value::Array((0..longest).map(at).collect())
        });
        prop_assert_eq!(across.finish(), expected.to_vec());

        // The elements as rows, each with a group of its own.
        let flat = |list: &ArrayRef| {
            let list = list.as_list::<i32>();
            let offsets = list.value_offsets();
            let place = |i: usize| usize::try_from(offsets[i]).unwrap();
            list.values().slice(place(0), place(list.len()) - place(0))
        };
        let args: Vec<ArrayRef> = args.iter().map(flat).collect();
        let weights = weights.as_ref().map(flat);
        let groups: Vec<usize> = (0..case.lists.concat().len()).map(|i| i * 7 % 3).collect();
        let mut rows = State::new(Arc::clone(&case.leaf), 3);
        rows.state.update(&args, Groups::Explicit(&groups), weights.as_ref(), 3).unwrap();
        let elements = case.lists.concat();
        let expected = [0, 1, 2].map(|group| {
            let own = elements.iter().zip(&groups).filter(|(_, of)| **of == group);
            case.formula(own.map(|(element, _)| element))
        });
        prop_assert_eq!(rows.finish(), expected.to_vec());
    }
}

#[test]
fn groups_of_lists_can_be_written_out() {
    let offsets = OffsetBuffer::from_lengths([2, 0, 3]);
    let runs = Groups::Runs {
        groups: &[4, 1, 0],
        offsets: &offsets,
    };
    let ramps = Groups::Ramps {
        first: &[4, 1, 0],
        offsets: &offsets,
    };
    assert_eq!(runs.of_each_value().as_ref(), [4, 4, 0, 0, 0]);
    assert_eq!(ramps.of_each_value().as_ref(), [4, 5, 0, 1, 2]);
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
        .update(
            &[to_arrow(ty, column)],
            Groups::Explicit(&vec![0; column.len()]),
            None,
            1,
        )
        .unwrap();
    state.finish().remove(0)
}

#[test]
fn each_leaf_computes_its_formula() {
    let mut dot = State::new(
        resolve("dot", &[HailType::Float64, HailType::Float64]).unwrap(),
        1,
    );
    let columns = [
        [Value::Float64(2.0), Value::Float64(3.0), Value::NA],
        [
            Value::Float64(0.5),
            Value::Float64(-1.0),
            Value::Float64(9.0),
        ],
    ];
    let columns = columns.map(|column| to_arrow(&HailType::Float64, &column));
    let groups = Groups::Explicit(&[0, 0, 0]);
    dot.state.update(&columns, groups, None, 1).unwrap();
    assert_eq!(dot.finish(), [Value::Float64(-2.0)]);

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
    assert_eq!(reduce("first", &HailType::Int32, &ints), Value::Int32(3));
    // It does not go on to the next.
    let [three, na, _] = ints;
    assert_eq!(reduce("first", &HailType::Int32, &[na, three]), Value::NA);
    let text = ["b", "a"].map(|text| Value::Str(text.into()));
    assert_eq!(reduce("first", &HailType::Str, &text), text[0]);

    // Wraps, as in Hail 2.
    let large = [Value::Int64(i64::MAX), Value::Int64(1)];
    assert_eq!(
        reduce("sum", &HailType::Int64, &large),
        Value::Int64(i64::MIN)
    );

    let mut count = State::new(resolve("count", &[]).unwrap(), 3);
    count
        .state
        .update(&[], Groups::Explicit(&[0, 2, 0]), None, 3)
        .unwrap();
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
        count.update(&[], Groups::Explicit(&[0]), Some(&real), 1),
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
        sum.state()
            .update(&[values], Groups::Explicit(&[0]), Some(&weights), 1),
        Err(AggError::LengthsDiffer(2, 3))
    );
}

#[test]
fn a_count_along_a_list_needs_the_list_or_its_length() {
    let count = resolve("count", &[]).unwrap();
    assert_eq!(
        over(Arc::clone(&count))
            .state()
            .update(&[], Groups::Explicit(&[0]), None, 1),
        Err(AggError::NoList)
    );
    // Counting along a list is the leaf, weighted by the length of the list.
    let mut state = count.state();
    let lengths: ArrayRef = Arc::new(UInt64Array::from(vec![3, 2]));
    state
        .update(&[], Groups::Explicit(&[0, 0]), Some(&lengths), 1)
        .unwrap();
    let total = state.finish(1);
    assert_eq!(
        from_arrow(&HailType::Int64, total.as_ref()),
        [Value::Int64(5)]
    );
}

/// Values for the cells of a tile for each of some groups. A tile can be large enough for whole words of
/// rows and columns, and some left over.
#[derive(Clone, Debug)]
struct TileCase {
    ty: HailType,
    /// The rows and columns of the tile of each group.
    sizes: Vec<[usize; 2]>,
    weighted: bool,
    rows: Vec<TileRow>,
}

/// The group, the five places, the value and the weight.
type TileRow = (usize, [Value; 5], Value, Value);

/// Whether two of them can be in the lists of one input row, which has one column of one tile, and a weight.
fn is_one_list(a: &TileRow, b: &TileRow) -> bool {
    (a.0, &a.1[2..], &a.3) == (b.0, &b.1[2..], &b.3)
}

fn tile_case(choices: &mut Choices) -> TileCase {
    let types = [
        HailType::Int32,
        HailType::Call,
        HailType::Int64,
        HailType::Float32,
        HailType::Float64,
        HailType::Bool,
    ];
    let ty = choices.pick(&types).clone();
    let mut size = || [(); 2].map(|()| *choices.pick(&[3, 0, 1, 2, 63, 64, 65, 130]));
    let sizes: Vec<[usize; 2]> = (0..3).map(|_| size()).collect();
    let weighted = choices.below(2) == 1;
    let int = |i: usize| Value::Int64(i64::try_from(i).unwrap());
    // With few, a group can have none that says how large its tile is.
    let count = if choices.one_in(4) { 4 } else { 40 };
    let mut row = || {
        let group = choices.below(3);
        let [rows, cols] = sizes[group];
        let mut ends = [(); 2].map(|()| choices.below(rows + 1));
        // Some ranges are empty, or the wrong way around.
        if !choices.one_in(8) {
            ends.sort_unstable();
        }
        if cols == 0 {
            ends[1] = ends[0];
        }
        let col = choices.below(cols.max(1));
        let mut places = [ends[0], ends[1], rows, col, cols].map(int);
        if choices.one_in(12) {
            places[choices.below(5)] = Value::NA;
        }
        let value = values::exact_value(choices, &ty);
        let row = (group, places, value, weight(choices, WeightType::Bool));
        (row, choices.one_in(3))
    };
    let mut rows: Vec<TileRow> = Vec::new();
    for _ in 0..count {
        let (mut row, is_alone) = row();
        // In the lists of the one before it, if they have one group.
        if let Some(before) = rows.last().filter(|before| !is_alone && before.0 == row.0) {
            row.1[2..].clone_from_slice(&before.1[2..]);
            row.3 = before.3.clone();
        }
        rows.push(row);
    }
    TileCase {
        ty,
        sizes,
        weighted,
        rows,
    }
}

impl TileCase {
    fn state(&self) -> State {
        State::new(tile_of_first(&self.ty).unwrap(), 3)
    }

    /// Each input row is in a list of its own for `over`.
    fn update(&self, state: &mut State, rows: &[TileRow]) {
        let in_lists = state.aggregator.signature().args[2] != HailType::Int64;
        let lists: Vec<&[TileRow]> = rows.chunk_by(is_one_list).collect();
        let column = |ty: &HailType, value: &dyn Fn(&[TileRow]) -> Value| {
            let values = lists.iter().map(|list| value(list));
            if in_lists {
                let lists: Vec<_> = values.map(|value| Value::Array(vec![value])).collect();
                return to_arrow(&HailType::array(ty.clone()), &lists);
            }
            to_arrow(ty, &values.collect::<Vec<_>>())
        };
        let list = |list: &[TileRow], value: &dyn Fn(&TileRow) -> Value| {
            let is_empty = |row: &TileRow| match &row.1[..2] {
                [Value::Int64(from), Value::Int64(to)] => from >= to,
                _ => true,
            };
            // If they are sent nowhere, they need not be there.
            if list.iter().all(is_empty) {
                return Value::Array(vec![]);
            }
            Value::Array(list.iter().map(value).collect())
        };
        let ints = HailType::array(HailType::Int64);
        let [from, to] = [0, 1].map(|i| {
            column(&ints, &|of| match (i, &of[0].1[2]) {
                // An input row with no list changes nothing, as one with no size.
                (1, Value::NA) => Value::NA,
                _ => list(of, &|row| row.1[i].clone()),
            })
        });
        let size = |of: &[TileRow]| match &of[0].1[2] {
            Value::NA => Value::Int64(i64::try_from(self.sizes[of[0].0][0]).unwrap()),
            size => size.clone(),
        };
        let mut args: Vec<ArrayRef> = vec![from, to, column(&HailType::Int64, &size)];
        args.extend([3, 4].map(|i| column(&HailType::Int64, &|of| of[0].1[i].clone())));
        let values = HailType::array(self.ty.clone());
        args.push(column(&values, &|of| list(of, &|row| row.2.clone())));
        let weights = self
            .weighted
            .then(|| column(&HailType::Bool, &|of| of[0].3.clone()));
        let groups: Vec<usize> = lists.iter().map(|list| list[0].0).collect();
        let groups = Groups::Explicit(&groups);
        let state = &mut state.state;
        state.update(&args, groups, weights.as_ref(), 3).unwrap();
    }

    /// The first value that reaches each cell, looked for one cell at a time.
    fn expected(&self, group: usize) -> Value {
        let has_places = |places: &[Value; 5]| !places[2..].contains(&Value::NA);
        let own = self.rows.iter().filter(|row| row.0 == group);
        let own: Vec<_> = own.filter(|(_, places, ..)| has_places(places)).collect();
        if own.is_empty() {
            return Value::Array(vec![]);
        }
        let cell = |row: usize, col: usize| {
            let [row, col] = [row, col].map(|place| i64::try_from(place).unwrap());
            let mut sent = own.iter().filter(|(_, places, _, weight)| {
                let [Value::Int64(from), Value::Int64(to), _, Value::Int64(at), _] = places else {
                    return false;
                };
                let counts = !self.weighted || *weight == Value::Bool(true);
                counts && (*from..*to).contains(&row) && *at == col
            });
            sent.next().map_or(Value::NA, |row| row.2.clone())
        };
        let [rows, cols] = self.sizes[group];
        let row = |row| Value::Array((0..cols).map(|col| cell(row, col)).collect());
        Value::Array((0..rows).map(row).collect())
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn a_tile_holds_the_first_value_sent_to_each_cell(
        case in generated(600, tile_case),
        at in 0..40_usize,
        first in 0..4_usize,
    ) {
        let expected: Vec<Value> = (0..3).map(|group| case.expected(group)).collect();
        let mut state = case.state();
        case.update(&mut state, &case.rows);
        prop_assert_eq!(&state.finish(), &expected);

        // As two states that are merged into other groups.
        let mut merged = case.state();
        let at = at.min(case.rows.len());
        for rows in [&case.rows[..at], &case.rows[at..]] {
            let mut state = case.state();
            case.update(&mut state, rows);
            let partial = state.state.partial(3);
            for (ty, column) in state.aggregator.signature().state.iter().zip(&partial) {
                prop_assert_eq!(column.data_type(), &ty.arrow());
            }
            merged.state.merge(&partial, Groups::Explicit(&[2, 1, 0]), 3).unwrap();
        }
        let mut merged = merged.finish();
        merged.reverse();
        prop_assert_eq!(&merged, &expected);

        // With the first groups taken out, also of a state that is given lists.
        let of_lists = State::new(over(tile_of_first(&case.ty).unwrap()), 3);
        for mut rest in [case.state(), of_lists] {
            case.update(&mut rest, &case.rows);
            let first = first.min(3);
            let mut taken = rest.state.split(first).unwrap();
            let ty = &rest.aggregator.signature().result;
            let taken = from_arrow(ty, taken.finish(first).as_ref());
            prop_assert_eq!(&taken[..], &expected[..first]);
            let rest = from_arrow(ty, rest.state.finish(3 - first).as_ref());
            prop_assert_eq!(&rest[..], &expected[first..]);
        }
    }
}

#[test]
fn a_tile_rejects_places_it_does_not_have() {
    let update = |rows: &[[i64; 5]]| {
        let tile = tile_of_first(&HailType::Int32).unwrap();
        let column =
            |i: usize| -> Vec<Value> { rows.iter().map(|row| Value::Int64(row[i])).collect() };
        let lists = |ty: HailType, column: Vec<Value>| {
            let lists = column.into_iter().map(|value| Value::Array(vec![value]));
            to_arrow(&HailType::array(ty), &lists.collect::<Vec<_>>())
        };
        let mut args = [0, 1].map(|i| lists(HailType::Int64, column(i))).to_vec();
        args.extend([2, 3, 4].map(|i| to_arrow(&HailType::Int64, &column(i))));
        args.push(lists(HailType::Int32, vec![Value::NA; rows.len()]));
        let groups = vec![0; rows.len()];
        tile.state()
            .update(&args, Groups::Explicit(&groups), None, 1)
    };
    let out_of_range = |place, length| Err(AggError::OutOfRange { place, length });
    assert_eq!(update(&[[0, 3, 3, 1, 2]]), Ok(()));
    assert_eq!(update(&[[0, 4, 3, 1, 2]]), out_of_range(3, 3));
    assert_eq!(update(&[[-1, 2, 3, 1, 2]]), out_of_range(-1, 3));
    assert_eq!(update(&[[0, 3, 3, 2, 2]]), out_of_range(2, 2));
    assert_eq!(
        update(&[[0, 3, 3, 1, 2], [0, 3, 3, 1, 4]]),
        Err(AggError::TilesDiffer(3, 2, 3, 4))
    );
    assert_eq!(
        update(&[[0, 1, 1 << 16, 1, 1 << 15]]),
        Err(AggError::TileTooLarge(1 << 16, 1 << 15))
    );
    assert!(tile_of_first(&HailType::Str).is_none());
}

/// The group, `x`, `y` if it is not `x`, and the weight.
type DotRow = (usize, Value, Option<Value>, Value);

/// Rows of two lists, for tiles that are of more rows than are multiplied at once, or fewer.
#[derive(Clone, Debug)]
struct DotCase {
    /// The rows and columns of the tile of each group.
    sizes: Vec<[usize; 2]>,
    weight: Option<WeightType>,
    /// The group, the two lists and the weight. If there is no second list, it is the first one again.
    rows: Vec<DotRow>,
}

fn dot_case(choices: &mut Choices) -> DotCase {
    let weight = *choices.pick(&[None, Some(WeightType::Bool), Some(WeightType::Real)]);
    let sizes = (0..2).map(|_| {
        let rows = *choices.pick(&[3, 0, 1, 2, 5]);
        let is_square = choices.below(2) == 1;
        [rows, if is_square { rows } else { choices.below(5) }]
    });
    let sizes: Vec<[usize; 2]> = sizes.collect();
    // Most are the values of a few rows over and over, which are enough to reach the limit.
    let is_long = choices.one_in(4);
    let is_odd = choices.one_in(3);
    // Whether a group has rows of one list and rows of two.
    let is_mixed = choices.below(2) == 1;
    let rows = (0..choices.below(8)).map(|_| {
        let group = choices.below(2);
        let [rows, cols] = sizes[group];
        let list_is_new = choices.below(2) == 1;
        let mut list = |length: usize| {
            if choices.one_in(12) {
                return Value::NA;
            }
            let value = |_| match choices.below(12) {
                0 if is_odd => Value::Float64(f64::INFINITY),
                1 if is_odd => Value::Float64(f64::NAN),
                _ => values::exact_value(choices, &HailType::Float64),
            };
            Value::Array((0..length).map(value).collect())
        };
        let x = list(rows);
        let y = (rows != cols).then(|| list(cols));
        let has_two = is_odd || group == 0;
        let y = y.or_else(|| (has_two || is_mixed && list_is_new).then(|| list(cols)));
        let scale = weight.map_or(Value::NA, |ty| self::weight(choices, ty));
        (group, x, y, scale)
    });
    let rows: Vec<_> = rows.collect();
    let times = if is_long { 130 } else { 1 };
    DotCase {
        sizes,
        weight,
        rows: std::iter::repeat_n(rows, times).flatten().collect(),
    }
}

impl DotCase {
    /// Rows that have the same list twice are given as one column, and the others as two.
    fn update(&self, state: &mut State, rows: &[DotRow]) {
        let list = HailType::array(HailType::Float64);
        for rows in rows.chunk_by(|a, b| a.2.is_none() == b.2.is_none()) {
            let column = |value: &dyn Fn(&DotRow) -> Value| {
                to_arrow(&list, &rows.iter().map(value).collect::<Vec<_>>())
            };
            let x = column(&|row| row.1.clone());
            let y = match rows[0].2 {
                None => Arc::clone(&x),
                Some(_) => column(&|row| row.2.clone().unwrap()),
            };
            let weights = self.weight.map(|ty| {
                let weights: Vec<Value> = rows.iter().map(|row| row.3.clone()).collect();
                weights_to_arrow(ty, 0, &weights)
            });
            let groups: Vec<usize> = rows.iter().map(|row| row.0).collect();
            let groups = Groups::Explicit(&groups);
            state
                .state
                .update(&[x, y], groups, weights.as_ref(), 2)
                .unwrap();
        }
    }

    /// The rows of each group as the elements of a few lists, for the aggregator along a list.
    fn update_along(&self, state: &mut State) {
        let list = HailType::array(HailType::Float64);
        for group in 0..2 {
            let own = self.rows.iter().filter(|row| row.0 == group);
            let own: Vec<&DotRow> = own.collect();
            for rows in own.chunk_by(|a, b| a.2.is_none() == b.2.is_none()) {
                let column = |ty: &HailType, value: &dyn Fn(&DotRow) -> Value| {
                    let elements = rows.iter().map(|row| value(row)).collect();
                    to_arrow(&HailType::array(ty.clone()), &[Value::Array(elements)])
                };
                let x = column(&list, &|row| row.1.clone());
                let y = match rows[0].2 {
                    None => Arc::clone(&x),
                    Some(_) => column(&list, &|row| row.2.clone().unwrap()),
                };
                let weights = self.weight.map(|ty| {
                    let weights: Vec<Value> = rows.iter().map(|row| row.3.clone()).collect();
                    let weights = weights_to_arrow(ty, 0, &weights);
                    let offsets = OffsetBuffer::from_lengths([rows.len()]);
                    let field = Field::new_list_field(weights.data_type().clone(), true);
                    Arc::new(ListArray::new(field.into(), offsets, weights, None)) as ArrayRef
                });
                let groups = Groups::Explicit(&[group]);
                let updated = state.state.update(&[x, y], groups, weights.as_ref(), 2);
                updated.unwrap();
            }
        }
    }

    /// The sum for each cell by itself.
    fn expected(&self, group: usize) -> Value {
        let own = self.rows.iter().filter(|row| row.0 == group);
        let own = own.filter_map(|(_, x, y, weight)| match (x, y.as_ref().unwrap_or(x)) {
            (Value::Array(x), Value::Array(y)) => Some((x, y, weight)),
            _ => None,
        });
        let own: Vec<_> = own.collect();
        if own.is_empty() {
            return Value::Array(vec![]);
        }
        let cell = |row: usize, col: usize| {
            let mut sum = 0.0;
            for (x, y, weight) in &own {
                let weight = self.weight.map_or(1.0, |_| factor(weight));
                if let (Value::Float64(x), Value::Float64(y)) = (&x[row], &y[col])
                    && weight != 0.0
                {
                    sum += x * y * weight;
                }
            }
            Value::Float64(sum)
        };
        let [rows, cols] = self.sizes[group];
        let row = |row| Value::Array((0..cols).map(|col| cell(row, col)).collect());
        Value::Array((0..rows).map(row).collect())
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn a_tile_of_dot_is_a_sum_for_each_cell(
        case in generated(400, dot_case),
        at in 0..1000_usize,
    ) {
        let expected: Vec<Value> = (0..2).map(|group| case.expected(group)).collect();
        let mut state = State::new(tile_of_dot(), 2);
        case.update(&mut state, &case.rows);
        prop_assert_eq!(&state.finish(), &expected);

        // As two states that are merged into other groups, and then given more.
        let (first, rest) = case.rows.split_at(at.min(case.rows.len()));
        let (one, two) = rest.split_at(rest.len() / 2);
        let mut merged = State::new(tile_of_dot(), 2);
        for rows in [first, one] {
            let mut state = State::new(tile_of_dot(), 2);
            case.update(&mut state, rows);
            let partial = state.state.partial(2);
            let ty = &state.aggregator.signature().state[0];
            prop_assert_eq!(partial[0].data_type(), &ty.arrow());
            merged.state.merge(&partial, Groups::Explicit(&[0, 1]), 2).unwrap();
        }
        case.update(&mut merged, two);
        prop_assert_eq!(&merged.finish(), &expected);

        // As lists of rows, which are multiplied where they are if there are enough.
        let mut state = State::new(over(tile_of_dot()), 2);
        case.update_along(&mut state);
        prop_assert_eq!(&state.finish(), &expected);
    }
}

#[test]
fn a_tile_of_dot_has_one_size() {
    let list = |lengths: &[usize]| {
        let one = |length: &usize| Value::Array(vec![Value::Float64(1.0); *length]);
        let lists: Vec<Value> = lengths.iter().map(one).collect();
        to_arrow(&HailType::array(HailType::Float64), &lists)
    };
    let update = |x: &[usize], y: &[usize]| {
        let groups = Groups::Explicit(&[0, 0]);
        tile_of_dot()
            .state()
            .update(&[list(x), list(y)], groups, None, 1)
    };
    assert_eq!(update(&[2, 2], &[3, 3]), Ok(()));
    let differ = Err(AggError::TilesDiffer(2, 3, 2, 4));
    assert_eq!(update(&[2, 2], &[3, 4]), differ);
    let large = Err(AggError::TileTooLarge(1 << 16, 1 << 15));
    assert_eq!(update(&[1 << 16, 1], &[1 << 15, 1]), large);
}
