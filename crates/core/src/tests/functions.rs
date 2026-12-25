//! Two generic suites over the registry: what is declared about each function, and what Hail 2
//! computes with it (`fixtures/scalar_functions.json`, written by `fixtures/generate.py`).

use std::collections::BTreeSet;
use std::sync::Arc;

use arrow::array::RecordBatch;
use arrow::datatypes::{Field, Schema};
use datafusion_expr::{Expr as DfExpr, col};
use proptest::prelude::*;
use serde_json::Value as Json;

use crate::functions::lists::take_places;
use crate::functions::{ScalarFunction, evaluate, literal, registry, resolve};
use crate::testing::{Choices, generated, values};
use crate::types::{HailType, Name, Value, from_arrow, to_arrow};

/// Apply a function to columns of arguments. Arguments listed in `constants` are given as
/// literals, from the first row.
fn apply(
    function: &ScalarFunction,
    types: &[HailType],
    rows: &[Vec<Value>],
    constants: &[usize],
) -> Result<Vec<Value>, String> {
    let result = (function.signature)(types).expect("a type the function takes");
    let mut fields = Vec::new();
    let mut columns = Vec::new();
    let mut args: Vec<DfExpr> = Vec::new();
    for (i, ty) in types.iter().enumerate() {
        let column: Vec<Value> = rows.iter().map(|row| row[i].clone()).collect();
        if constants.contains(&i) {
            args.push(literal(ty, &column[0]));
        } else {
            args.push(col(format!("x{i}")));
        }
        fields.push(Field::new(format!("x{i}"), ty.arrow(), true));
        columns.push(to_arrow(ty, &column));
    }
    let batch = RecordBatch::try_new(Arc::new(Schema::new(fields)), columns).unwrap();
    let array = evaluate(&(function.build)(types, args), &batch).map_err(|e| e.to_string())?;
    assert_eq!(array.data_type(), &result.arrow(), "{}", function.name);
    Ok(from_arrow(&result, array.as_ref()))
}

fn parse_type(name: &str) -> HailType {
    match name {
        "bool" => HailType::Bool,
        "int32" => HailType::Int32,
        "int64" => HailType::Int64,
        "float32" => HailType::Float32,
        "float64" => HailType::Float64,
        "str" => HailType::Str,
        "call" => HailType::Call,
        "array<int32>" => HailType::array(HailType::Int32),
        other => panic!("no type {other}"),
    }
}

fn parse_value(ty: &HailType, json: &Json) -> Value {
    if json.is_null() {
        return Value::NA;
    }
    let int32 = || i32::try_from(json.as_i64().unwrap()).unwrap();
    match ty {
        HailType::Bool => Value::Bool(json.as_bool().unwrap()),
        HailType::Int32 => Value::Int32(int32()),
        HailType::Call => Value::Call(int32()),
        HailType::Int64 => Value::Int64(json.as_i64().unwrap()),
        HailType::Float32 => Value::Float32(json.as_str().unwrap().parse().unwrap()),
        HailType::Float64 => Value::Float64(json.as_str().unwrap().parse().unwrap()),
        HailType::Str => Value::Str(json.as_str().unwrap().into()),
        HailType::Array(element) => Value::Array(
            json.as_array()
                .unwrap()
                .iter()
                .map(|x| parse_value(element, x))
                .collect(),
        ),
        HailType::Struct(_) => unreachable!("no fixture has a struct"),
    }
}

#[test]
fn every_function_computes_what_hail_2_does() {
    let fixtures: Vec<Json> =
        serde_json::from_str(include_str!("../../fixtures/scalar_functions.json")).unwrap();
    let mut covered = BTreeSet::new();
    let mut wrong = Vec::new();
    for fixture in &fixtures {
        let name = fixture["function"].as_str().unwrap();
        let types: Vec<HailType> = fixture["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|ty| parse_type(ty.as_str().unwrap()))
            .collect();
        let (function, result) = resolve(name, &types).expect(name);
        assert_eq!(result, parse_type(fixture["result"].as_str().unwrap()));
        covered.insert(function.name);

        let (mut rows, mut expected) = (Vec::new(), Vec::new());
        for case in fixture["cases"].as_array().unwrap() {
            let args = case[0].as_array().unwrap();
            let row: Vec<Value> = types
                .iter()
                .zip(args)
                .map(|(ty, x)| parse_value(ty, x))
                .collect();
            if case[1] != "raises" {
                rows.push(row);
                expected.push(parse_value(&result, &case[1]));
            } else if name == "[]" {
                // A deliberate difference: an index out of bounds is missing.
                rows.push(row);
                expected.push(Value::NA);
            } else if apply(function, &types, std::slice::from_ref(&row), &[]).is_ok() {
                wrong.push(format!("{name}{row:?} should raise"));
            }
        }
        let mut check = |rows: &[Vec<Value>], expected: &[Value], constants: &[usize]| {
            let actual = apply(function, &types, rows, constants).unwrap();
            for ((row, actual), expected) in rows.iter().zip(&actual).zip(expected) {
                if actual != expected {
                    let args: Vec<String> = row.iter().map(ToString::to_string).collect();
                    wrong.push(format!(
                        "{name}({}) = {actual}, not {expected}",
                        args.join(", ")
                    ));
                }
            }
        };
        check(&rows, &expected, &[]);
        // Some forms differ when an argument is a constant.
        for constant in 0..types.len() {
            for (row, expected) in rows.iter().zip(&expected) {
                check(
                    std::slice::from_ref(row),
                    std::slice::from_ref(expected),
                    &[constant],
                );
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(40)].join("\n")
    );
    let all: BTreeSet<_> = registry().iter().map(|function| function.name).collect();
    assert_eq!(covered, all, "every function has a fixture");
}

/// A function, argument types it takes, and a row of arguments.
fn call(choices: &mut Choices) -> (usize, Vec<HailType>, Vec<Value>) {
    let index = choices.below(registry().len());
    let function = &registry()[index];
    let mut pool: Vec<HailType> = vec![
        HailType::Bool,
        HailType::Int32,
        HailType::Int64,
        HailType::Float32,
        HailType::Float64,
        HailType::Str,
        HailType::Call,
        HailType::array(HailType::Int32),
        HailType::array(HailType::Str),
    ];
    pool.push(HailType::Struct(vec![(Name::from("x"), HailType::Int32)]));
    let mut taken: Vec<Vec<HailType>> = Vec::new();
    for a in &pool {
        if function.strict.len() == 1 {
            taken.push(vec![a.clone()]);
        } else {
            taken.extend(pool.iter().map(|b| vec![a.clone(), b.clone()]));
        }
    }
    taken.retain(|types| (function.signature)(types).is_some());
    let types = choices.pick(&taken).clone();
    let row = types.iter().map(|ty| values::value(choices, ty)).collect();
    (index, types, row)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn what_is_declared_about_a_function_is_true((index, types, row) in generated(30, call)) {
        let function = &registry()[index];
        for (i, strict) in function.strict.iter().enumerate() {
            if *strict {
                let mut row = row.clone();
                row[i] = Value::NA;
                prop_assert_eq!(apply(function, &types, &[row], &[]).unwrap(), vec![Value::NA]);
            }
        }
        for annihilator in function.annihilators {
            let mut row = row.clone();
            row[annihilator.argument] = annihilator.value.clone();
            prop_assert_eq!(
                apply(function, &types, &[row], &[]).unwrap(),
                vec![annihilator.result.clone()]
            );
        }
        let result = apply(function, &types, std::slice::from_ref(&row), &[]);
        prop_assert_eq!(&result, &apply(function, &types, &[row], &[]), "not pure");
        prop_assert!(result.is_ok() || !function.never_raises, "{:?}", result);
    }
}

#[test]
fn a_function_is_found_by_the_types_it_takes() {
    assert_eq!(
        resolve("/", &[HailType::Int32, HailType::Int32]).unwrap().1,
        HailType::Float64
    );
    assert!(resolve("+", &[HailType::Int32, HailType::Float64]).is_none());
    assert!(resolve("+", &[HailType::Int32]).is_none());
    assert!(resolve("no such function", &[]).is_none());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// The places are one list for every row, or a list on each row.
    #[test]
    fn take_places_reads_each_place_of_the_list(
        (lists, places, one, before) in generated(200, |c| {
            let ty = HailType::array(HailType::Int32);
            let lists: Vec<Value> = (0..c.below(5)).map(|_| values::value(c, &ty)).collect();
            let mut list = || match c.below(6) {
                5 => Value::NA,
                n => Value::Array((0..n).map(|_| match c.below(24) {
                    0 => Value::Int64(3),
                    1 => Value::Int64(-1),
                    2..6 => Value::NA,
                    place => Value::Int64(i64::try_from(place % 2).unwrap()),
                }).collect()),
            };
            let one = list();
            let places: Vec<Value> = lists.iter().map(|_| list()).collect();
            (lists, places, one, c.below(3))
        })
    ) {
        let (ints, longs) = (HailType::Int32, HailType::Int64);
        let (list_type, place_type) = (HailType::array(ints), HailType::array(longs));
        let shared = vec![one.clone(); lists.len()];
        for (is_shared, places) in [(true, &shared), (false, &places)] {
            // `None` is a place outside its list, which raises.
            let expected: Option<Vec<Value>> = lists.iter().zip(places).map(|row| {
                let (Value::Array(list), Value::Array(places)) = row else {
                    return Some(Value::NA);
                };
                places.iter().map(|place| match place {
                    Value::Int64(place) => list.get(usize::try_from(*place).ok()?).cloned(),
                    _ => Some(Value::NA),
                }).collect::<Option<Vec<Value>>>().map(Value::Array)
            }).collect();

            let column = |ty: &HailType, rows: &[Value]| {
                let first = vec![Value::Array(vec![Value::NA]); before];
                to_arrow(ty, &[&first[..], rows].concat()).slice(before, rows.len())
            };
            let schema = Schema::new(vec![
                Field::new("list", list_type.arrow(), true),
                Field::new("places", place_type.arrow(), true),
            ]);
            let columns = vec![column(&list_type, &lists), column(&place_type, places)];
            let batch = RecordBatch::try_new(Arc::new(schema), columns).unwrap();
            let at = if is_shared { literal(&place_type, &one) } else { col("places") };
            let taken = evaluate(&take_places(col("list"), at), &batch).ok();
            prop_assert_eq!(taken.map(|taken| from_arrow(&list_type, taken.as_ref())), expected);
        }
    }
}
