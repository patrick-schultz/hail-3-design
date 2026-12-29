//! Two generic suites over the registry: what is declared about each function, and what Hail 2
//! computes with it (`fixtures/scalar_functions.json`, written by `fixtures/generate.py`).

use std::collections::BTreeSet;
use std::sync::Arc;

use arrow::array::{AsArray, RecordBatch, UInt64Array};
use arrow::compute::take;
use arrow::datatypes::{DataType, Field, Schema};
use datafusion_expr::{Expr as DfExpr, cast, col};
use proptest::prelude::*;
use serde_json::Value as Json;

use crate::functions::lists::{
    places_of, search, searchsorted, shared, take_place, take_places, transposed, unshared,
};
use crate::functions::runs::{intersect, runs_of};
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
        "array<int64>" => HailType::array(HailType::Int64),
        "array<str>" => HailType::array(HailType::Str),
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
            } else if ["[]", "lgt_to_gt"].contains(&name) {
                // A deliberate difference: an index out of bounds is missing, and so is a call with an
                // allele that is not there.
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
    pool.push(HailType::array(HailType::Int64));
    if function.strict.len() > 2 {
        // These are all functions of a call.
        let of_calls = [
            HailType::Call,
            HailType::Str,
            HailType::array(HailType::Str),
            HailType::array(HailType::Int64),
        ];
        pool.retain(|ty| of_calls.contains(ty));
    }
    let mut taken: Vec<Vec<HailType>> = vec![vec![]];
    for _ in function.strict {
        let with = |before: Vec<HailType>| -> Vec<_> {
            let types = pool.iter();
            types
                .map(|ty| [&before[..], std::slice::from_ref(ty)].concat())
                .collect()
        };
        taken = taken.into_iter().flat_map(with).collect();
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
        let repeated = vec![one.clone(); lists.len()];
        for (is_shared, places) in [(true, &repeated), (false, &places)] {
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
            for list in [col("list"), shared(col("list"), &DataType::Int32)] {
                let taken = evaluate(&take_places(list, at.clone()), &batch).ok();
                let taken = taken.map(|taken| from_arrow(&list_type, taken.as_ref()));
                prop_assert_eq!(&taken, &expected);
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// The list is one for every row, or a shared one on each, with every number between its ends or not.
    #[test]
    fn places_of_finds_each_value_in_the_list(
        (lists, values, before) in generated(400, |c| {
            let rising = |c: &mut Choices, one_in: usize| -> Vec<Value> {
                let start = c.below(4);
                let numbers = start..start + c.below(9);
                let numbers = numbers.filter(|_| one_in == 0 || c.below(one_in) > 0);
                let numbers = numbers.map(|number| Value::Int64(i64::try_from(number).unwrap()));
                numbers.collect()
            };
            let lists: Vec<_> = (0..1 + c.below(4)).map(|_| {
                let one_in = *c.pick(&[0, 3]);
                Value::Array(rising(c, one_in))
            }).collect();
            let values: Vec<_> = lists.iter().map(|_| match c.below(8) {
                0 => Value::NA,
                _ => Value::Array(rising(c, 2)),
            }).collect();
            (lists, values, c.below(3))
        })
    ) {
        let ty = HailType::array(HailType::Int64);
        let place = |list: &Value, values: &Value| {
            let (Value::Array(list), Value::Array(values)) = (list, values) else {
                return Value::NA;
            };
            let place = |value| list.iter().position(|other| other == value);
            let places = values.iter().map(|value| match place(value) {
                Some(place) => Value::Int64(i64::try_from(place).unwrap()),
                None => Value::NA,
            });
            Value::Array(places.collect())
        };
        let column = |rows: &[Value]| {
            let first = vec![Value::Array(vec![Value::Int64(1)]); before];
            to_arrow(&ty, &[&first[..], rows].concat()).slice(before, rows.len())
        };
        let schema = ["list", "values"].map(|name| Field::new(name, ty.arrow(), true));
        let batch = vec![column(&lists), column(&values)];
        let batch = RecordBatch::try_new(Arc::new(Schema::new(schema.to_vec())), batch).unwrap();
        let on_each = (shared(col("list"), &DataType::Int64), lists.clone());
        let one = (literal(&ty, &lists[0]), vec![lists[0].clone(); lists.len()]);
        for (list, lists) in [on_each, one] {
            let found = evaluate(&places_of(list, col("values")), &batch).unwrap();
            let expected: Vec<Value> =
                lists.iter().zip(&values).map(|(list, values)| place(list, values)).collect();
            prop_assert_eq!(from_arrow(&ty, found.as_ref()), expected);
        }
    }
}

/// Runs of the first points that do not overlap, as where they start and where they end.
fn some_runs(choices: &mut Choices) -> Vec<(i32, i32)> {
    let mut at = 0;
    let runs = (0..choices.below(5)).map(|_| {
        let mut upto = |bound| i32::try_from(choices.below(bound)).unwrap();
        let start = at + upto(3);
        at = start + 1 + upto(4);
        (start, at)
    });
    runs.collect()
}

fn ends_of(runs: &[Vec<(i32, i32)>]) -> [Vec<Value>; 2] {
    [|run: &(i32, i32)| run.0, |run: &(i32, i32)| run.1].map(|end| {
        let list = |runs: &Vec<_>| Value::Array(runs.iter().map(end).map(Value::Int32).collect());
        runs.iter().map(list).collect()
    })
}

/// The runs on each row that a function of runs gives, each with its places.
fn runs_in(array: &dyn arrow::array::Array) -> Vec<Vec<Vec<Value>>> {
    let lists = array.as_struct().columns().iter().enumerate();
    let lists = lists.map(|(i, list)| {
        let ty = if i < 2 {
            HailType::Int32
        } else {
            HailType::Int64
        };
        from_arrow(&HailType::array(ty), list.as_ref())
    });
    let lists: Vec<Vec<Value>> = lists.collect();
    let of_row = |row: usize| {
        let lists = lists.iter().map(|list| match &list[row] {
            Value::Array(list) => list.clone(),
            other => panic!("{other:?} is no list"),
        });
        let lists: Vec<Vec<Value>> = lists.collect();
        let of_run = |i: usize| lists.iter().map(|list| list[i].clone()).collect();
        (0..lists[0].len()).map(of_run).collect()
    };
    (0..array.len()).map(of_row).collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// The other runs are on each row, or one list for every row.
    #[test]
    fn runs_meet_where_they_have_a_point_in_common(
        (runs, others, before) in generated(300, |c| {
            let runs: Vec<_> = (0..1 + c.below(4)).map(|_| some_runs(c)).collect();
            let others: Vec<_> = runs.iter().map(|_| some_runs(c)).collect();
            (runs, others, c.below(3))
        })
    ) {
        let ty = HailType::array(HailType::Int32);
        let ([los, his], [other_los, other_his]) = (ends_of(&runs), ends_of(&others));
        let batch = [&los, &his, &other_los, &other_his].map(|column| (&ty, &column[..]));
        let batch = batch_after(before, &batch);
        let on_each = [col("c2"), col("c3")];
        let one = [&other_los, &other_his].map(|ends| literal(&ty, &ends[0]));
        let first = vec![others[0].clone(); others.len()];
        for (args, others) in [(on_each, &others), (one, &first)] {
            let found = evaluate(&intersect([col("c0"), col("c1")], args), &batch).unwrap();
            let expected: Vec<Vec<Vec<Value>>> = runs.iter().zip(others).map(|(runs, others)| {
                let pairs = runs.iter().enumerate().flat_map(|(i, run)| {
                    others.iter().enumerate().map(move |(j, other)| (i, run, j, other))
                });
                let met = pairs.filter_map(|(i, run, j, other)| {
                    let points: Vec<i32> =
                        (run.0..run.1).filter(|point| (other.0..other.1).contains(point)).collect();
                    let [i, j] = [i, j].map(|place| Value::Int64(i64::try_from(place).unwrap()));
                    Some(vec![Value::Int32(*points.first()?), Value::Int32(points.last()? + 1), i, j])
                });
                met.collect()
            }).collect();
            prop_assert_eq!(runs_in(found.as_ref()), expected);
        }
    }

    /// A place is a run of one point. So where a list has only some places, or runs, the search for its places in
    /// a list that numbers every place finds what [`intersect`] does.
    #[test]
    fn a_place_is_a_run_of_one_point(
        (runs, points, numbers, before) in generated(300, |c| {
            let rows = 1 + c.below(4);
            let some = |c: &mut Choices, one_in: usize| -> Vec<i32> {
                (0..30).filter(|_| !c.one_in(one_in)).collect()
            };
            let runs: Vec<_> = (0..rows).map(|_| some_runs(c)).collect();
            let points: Vec<_> = (0..rows).map(|_| some(c, 2)).collect();
            let numbers: Vec<_> = (0..rows).map(|_| some(c, 3)).collect();
            (runs, points, numbers, c.below(3))
        })
    ) {
        let of_one = |points: &Vec<i32>| points.iter().map(|at| (*at, at + 1)).collect();
        let of_one = |rows: &[Vec<i32>]| rows.iter().map(of_one).collect::<Vec<Vec<_>>>();
        let int32 = HailType::array(HailType::Int32);
        let int64 = HailType::array(HailType::Int64);
        let listed = ends_of(&of_one(&numbers));
        let met = |ends: &[Vec<Value>; 2]| -> Vec<Vec<[i64; 2]>> {
            let columns = [&ends[0], &ends[1], &listed[0], &listed[1]];
            let batch = batch_after(before, &columns.map(|column| (&int32, &column[..])));
            let others = [col("c2"), col("c3")];
            let found = evaluate(&intersect([col("c0"), col("c1")], others), &batch).unwrap();
            let places = |run: &Vec<Value>| [2, 3].map(|i| match run[i] {
                Value::Int64(place) => place,
                ref other => panic!("{other:?} is no place"),
            });
            runs_in(found.as_ref()).iter().map(|row| row.iter().map(places).collect()).collect()
        };
        let ints = |found: Vec<Value>| -> Vec<Vec<Option<i64>>> {
            let int = |value: &Value| match value {
                Value::Int64(place) => Some(*place),
                _ => None,
            };
            let row = |row: &Value| match row {
                Value::Array(row) => row.iter().map(int).collect(),
                other => panic!("{other:?} is no list"),
            };
            found.iter().map(row).collect()
        };

        // Only some places: the place of each that is found.
        let long = |lists: &[Vec<i32>]| -> Vec<Value> {
            let list = |list: &Vec<i32>| list.iter().map(|at| Value::Int64((*at).into())).collect();
            lists.iter().map(|row| Value::Array(list(row))).collect()
        };
        let columns = [long(&numbers), long(&points)];
        let batch = batch_after(before, &columns.each_ref().map(|column| (&int64, &column[..])));
        let shared_list = shared(col("c0"), &DataType::Int64);
        let found = evaluate(&places_of(shared_list, col("c1")), &batch).unwrap();
        let found = ints(from_arrow(&int64, found.as_ref())).into_iter().map(|row| {
            let places = (0..).zip(row).filter_map(|(i, place)| Some([i, place?]));
            places.collect::<Vec<_>>()
        });
        prop_assert_eq!(found.collect::<Vec<_>>(), met(&ends_of(&of_one(&points))));

        // Runs: every place from the first that is not before the start to the first that is not before the end.
        let ends = ends_of(&runs);
        let columns = [&listed[0], &ends[0], &ends[1]].map(|column| (&int32, &column[..]));
        let batch = batch_after(before, &columns);
        let [from, to] = ["c1", "c2"].map(|end| {
            let found = evaluate(&searchsorted(vec![col("c0")], vec![col(end)]), &batch).unwrap();
            ints(from_arrow(&int64, found.as_ref()))
        });
        let covered = from.iter().zip(&to).map(|(from, to)| {
            let ends = (0..).zip(from.iter().zip(to));
            let places = ends.flat_map(|(i, (from, to))| (from.unwrap()..to.unwrap()).map(move |place| [i, place]));
            places.collect::<Vec<_>>()
        });
        prop_assert_eq!(covered.collect::<Vec<_>>(), met(&ends));
    }

    /// Those with no point, or with no end, are left out.
    #[test]
    fn intervals_that_have_a_point_are_runs(
        (runs, empty, before) in generated(300, |c| {
            let runs: Vec<_> = (0..1 + c.below(4)).map(|_| some_runs(c)).collect();
            let empty: Vec<Vec<bool>> =
                runs.iter().map(|runs| runs.iter().map(|_| c.one_in(4)).collect()).collect();
            (runs, empty, c.below(3))
        })
    ) {
        let ty = HailType::array(HailType::Int32);
        let given: Vec<Vec<(i32, i32)>> = runs.iter().zip(&empty).map(|(runs, empty)| {
            let run = |((lo, hi), is_empty): (&(i32, i32), &bool)| (*lo, if *is_empty { *lo } else { *hi });
            runs.iter().zip(empty).map(run).collect()
        }).collect();
        let ends = ends_of(&given).map(|lists| lists.into_iter().map(|list| match list {
            Value::Array(mut list) => {
                list.push(Value::NA);
                Value::Array(list)
            }
            other => other,
        }).collect::<Vec<_>>());
        let batch = batch_after(before, &ends.each_ref().map(|column| (&ty, &column[..])));
        let found = evaluate(&runs_of(col("c0"), col("c1")), &batch).unwrap();
        let expected: Vec<Vec<Vec<Value>>> = given.iter().map(|runs| {
            let runs = runs.iter().enumerate().filter(|(_, (lo, hi))| lo < hi);
            let runs = runs.map(|(i, (lo, hi))| {
                vec![Value::Int32(*lo), Value::Int32(*hi), Value::Int64(i64::try_from(i).unwrap())]
            });
            runs.collect()
        }).collect();
        prop_assert_eq!(runs_in(found.as_ref()), expected);
    }
}

#[test]
fn intervals_that_overlap_are_an_error() {
    let ty = HailType::array(HailType::Int32);
    let [los, his] = ends_of(&[vec![(1, 4), (4, 9), (8, 12)]]);
    let batch = batch_after(0, &[(&ty, &los), (&ty, &his)]);
    let error = evaluate(&runs_of(col("c0"), col("c1")), &batch).unwrap_err();
    let error = error.to_string();
    assert!(
        error.ends_with("the intervals [4, 9) and [8, 12) overlap"),
        "{error}"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// The list is one for every row, or one on each.
    #[test]
    fn take_place_reads_one_place_of_the_list(
        (lists, places, before) in generated(200, |c| {
            let ty = HailType::array(HailType::Int32);
            let lists: Vec<Value> = (0..c.below(5)).map(|_| values::value(c, &ty)).collect();
            let place = |c: &mut Choices| match c.below(16) {
                0 => Value::Int64(3),
                1 => Value::Int64(-1),
                2..5 => Value::NA,
                place => Value::Int64(i64::try_from(place % 2).unwrap()),
            };
            let places: Vec<Value> = lists.iter().map(|_| place(c)).collect();
            (lists, places, c.below(3))
        })
    ) {
        let list_type = HailType::array(HailType::Int32);
        let shared = vec![lists.first().cloned().unwrap_or(Value::NA); lists.len()];
        for (is_shared, lists) in [(true, &shared), (false, &lists)] {
            // `None` is a place outside its list, which raises.
            let expected: Option<Vec<Value>> = lists.iter().zip(&places).map(|row| match row {
                (Value::Array(list), Value::Int64(place)) => {
                    list.get(usize::try_from(*place).ok()?).cloned()
                }
                _ => Some(Value::NA),
            }).collect();
            let batch = batch_after(before, &[(&list_type, lists), (&HailType::Int64, &places)]);
            let list = if is_shared && !lists.is_empty() {
                literal(&list_type, &lists[0])
            } else {
                col("c0")
            };
            let taken = evaluate(&take_place(list, col("c1")), &batch).ok();
            let taken = taken.map(|taken| from_arrow(&HailType::Int32, taken.as_ref()));
            prop_assert_eq!(taken, expected);
        }
    }

    /// The key has one or two parts, and its lists are one for every row, or on each.
    #[test]
    fn a_search_finds_the_place_of_a_key(
        (types, keys, asked, before) in generated(300, |c| {
            let sortable = [HailType::Str, HailType::Int32, HailType::Int64, HailType::Bool];
            let count = 1 + c.below(2);
            let types: Vec<HailType> = (0..count).map(|_| c.pick(&sortable).clone()).collect();
            // Few values, so that some are found.
            let part = |c: &mut Choices, ty: &HailType| {
                let small = c.below(5);
                match ty {
                    _ if small == 4 => Value::NA,
                    HailType::Str => Value::Str(["", "a", "ab", "b"][small].into()),
                    HailType::Int32 => Value::Int32([i32::MIN, -1, 0, 7][small]),
                    HailType::Int64 => Value::Int64([-1, 0, 7, i64::MAX][small]),
                    _ => Value::Bool(small.is_multiple_of(2)),
                }
            };
            let key = |c: &mut Choices| types.iter().map(|ty| part(c, ty)).collect::<Vec<_>>();
            let rows = 1 + c.below(4);
            let keys: Vec<Vec<Vec<Value>>> = (0..rows).map(|_| {
                let mut keys: Vec<_> = (0..c.below(8)).map(|_| key(c)).collect();
                let order = |a: &Vec<Value>, b: &Vec<Value>| {
                    let mut parts = a.iter().zip(b).map(|(a, b)| a.sort_order(b));
                    parts.find(|order| order.is_ne()).unwrap_or(std::cmp::Ordering::Equal)
                };
                keys.sort_by(order);
                keys.dedup();
                keys
            }).collect();
            let asked: Vec<Vec<Value>> = (0..rows).map(|_| key(c)).collect();
            (types, keys, asked, c.below(3))
        })
    ) {
        let shared = vec![keys[0].clone(); keys.len()];
        for (is_shared, keys) in [(true, &shared), (false, &keys)] {
            let expected: Vec<Value> = keys.iter().zip(&asked).map(|(keys, asked)| {
                let known = !asked.contains(&Value::NA);
                let place = keys.iter().position(|key| known && key == asked);
                place.map_or(Value::NA, |place| Value::Int64(i64::try_from(place).unwrap()))
            }).collect();
            let list_types: Vec<_> = types.iter().map(|ty| HailType::array(ty.clone())).collect();
            let lists: Vec<Vec<Value>> = (0..types.len()).map(|part| {
                let list = |keys: &Vec<Vec<Value>>| {
                    Value::Array(keys.iter().map(|key| key[part].clone()).collect())
                };
                keys.iter().map(list).collect()
            }).collect();
            let values: Vec<Vec<Value>> = (0..types.len()).map(|part| {
                asked.iter().map(|key| key[part].clone()).collect()
            }).collect();
            let columns: Vec<_> = list_types.iter().zip(&lists).chain(types.iter().zip(&values))
                .map(|(ty, values)| (ty, &values[..]))
                .collect();
            let batch = batch_after(before, &columns);
            let list = |part: usize| if is_shared {
                literal(&list_types[part], &lists[part][0])
            } else {
                col(format!("c{part}"))
            };
            let value = |part: usize| col(format!("c{}", types.len() + part));
            let parts = 0..types.len();
            let found = search(parts.clone().map(list).collect(), parts.map(value).collect());
            let found = evaluate(&found, &batch).unwrap();
            prop_assert_eq!(from_arrow(&HailType::Int64, found.as_ref()), expected);
        }
    }
}

proptest! {
    #[test]
    fn searchsorted_counts_the_places_before_a_value(
        (keys, asked, before) in generated(100, |c| {
            let int = |c: &mut Choices| match i32::try_from(c.below(6)).unwrap() {
                5 => Value::NA,
                small => Value::Int32(small),
            };
            let rows = 1 + c.below(4);
            let keys: Vec<Vec<Value>> = (0..rows).map(|_| {
                let mut keys: Vec<_> = (0..c.below(8)).map(|_| int(c)).collect();
                keys.sort_by(Value::sort_order);
                keys
            }).collect();
            let asked: Vec<Value> = (0..rows).map(|_| int(c)).collect();
            (keys, asked, c.below(3))
        })
    ) {
        let expected = keys.iter().zip(&asked).map(|(keys, asked)| {
            let earlier = keys.iter().filter(|key| key.sort_order(asked).is_lt()).count();
            if *asked == Value::NA { Value::NA } else { Value::Int64(i64::try_from(earlier).unwrap()) }
        });
        let lists: Vec<Value> = keys.iter().map(|keys| Value::Array(keys.clone())).collect();
        let ty = HailType::array(HailType::Int32);
        let batch = batch_after(before, &[(&ty, &lists), (&HailType::Int32, &asked)]);
        let expected: Vec<_> = expected.collect();
        for list in [col("c0"), shared(col("c0"), &DataType::Int32)] {
            let found = evaluate(&searchsorted(vec![list], vec![col("c1")]), &batch).unwrap();
            prop_assert_eq!(&from_arrow(&HailType::Int64, found.as_ref()), &expected);
        }
        let long = shared(col("c0"), &DataType::Int64);
        let asked = cast(col("c1"), DataType::Int64);
        let found = evaluate(&searchsorted(vec![long], vec![asked]), &batch).unwrap();
        prop_assert_eq!(&from_arrow(&HailType::Int64, found.as_ref()), &expected);
    }

    /// The values rise in most of the lists, and there can be more of them than keys, or fewer.
    #[test]
    fn searchsorted_takes_lists_of_values(
        (rows, before) in generated(300, |c| {
            let has_na = c.one_in(3);
            let list = |c: &mut Choices, length: usize, is_sorted: bool| {
                let int = |c: &mut Choices| match i32::try_from(c.below(12)).unwrap() {
                    11 if has_na => Value::NA,
                    small => Value::Int32(small),
                };
                let mut list: Vec<_> = (0..length).map(|_| int(c)).collect();
                if is_sorted {
                    list.sort_by(Value::sort_order);
                }
                list
            };
            let rows: Vec<[Option<Vec<Value>>; 2]> = (0..1 + c.below(4)).map(|_| {
                let (keys, asked) = (*c.pick(&[4, 0, 1, 40]), *c.pick(&[3, 0, 1, 12]));
                let is_sorted = !c.one_in(4);
                let lists = [list(c, keys, true), list(c, asked, is_sorted)];
                lists.map(|list| (!(has_na && c.one_in(8))).then_some(list))
            }).collect();
            (rows, c.below(3))
        })
    ) {
        let expected = rows.iter().map(|[keys, asked]| {
            let Some(asked) = asked else { return Value::NA };
            let place = |asked: &Value| match keys {
                Some(keys) if *asked != Value::NA => {
                    let earlier = keys.iter().filter(|key| key.sort_order(asked).is_lt());
                    Value::Int64(i64::try_from(earlier.count()).unwrap())
                }
                _ => Value::NA,
            };
            Value::Array(asked.iter().map(place).collect())
        });
        let expected: Vec<_> = expected.collect();
        let column = |i: usize| -> Vec<Value> {
            let lists = rows.iter().map(|row| row[i].clone());
            lists.map(|list| list.map_or(Value::NA, Value::Array)).collect()
        };
        let [keys, asked] = [0, 1].map(column);
        let ty = HailType::array(HailType::Int32);
        let batch = batch_after(before, &[(&ty, &keys), (&ty, &asked)]);
        let places = HailType::array(HailType::Int64);
        for (element, long) in [(DataType::Int32, false), (DataType::Int64, true)] {
            let asked = match long {
                true => cast(col("c1"), places.arrow()),
                false => col("c1"),
            };
            let key = shared(col("c0"), &element);
            let found = evaluate(&searchsorted(vec![key], vec![asked]), &batch).unwrap();
            prop_assert_eq!(found.data_type(), &places.arrow());
            prop_assert_eq!(&from_arrow(&places, found.as_ref()), &expected);
        }
        // The first list of keys, for every row.
        let key = literal(&ty, &keys[0]);
        let found = evaluate(&searchsorted(vec![key], vec![col("c1")]), &batch).unwrap();
        prop_assert_eq!(&from_arrow(&places, found.as_ref())[..1], &expected[..1]);
    }
}

proptest! {
    /// Taking rows changes the order of the elements, or leaves some out.
    #[test]
    fn unshared_lists_are_the_lists_that_were_shared(
        (lists, taken, before) in generated(100, |c| {
            let element = |c: &mut Choices| match i32::try_from(c.below(6)).unwrap() {
                5 => Value::NA,
                small => Value::Int32(small),
            };
            let list = |c: &mut Choices| match c.below(6) {
                5 => Value::NA,
                length => Value::Array((0..length).map(|_| element(c)).collect()),
            };
            let lists: Vec<Value> = (0..1 + c.below(5)).map(|_| list(c)).collect();
            let taken: Option<Vec<usize>> = (c.below(2) == 0)
                .then(|| (0..c.below(6)).map(|_| c.below(lists.len())).collect());
            (lists, taken, c.below(3))
        })
    ) {
        let ty = HailType::array(HailType::Int32);
        let batch = batch_after(before, &[(&ty, &lists)]);
        let views = evaluate(&shared(col("c0"), &DataType::Int32), &batch).unwrap();
        let (views, expected) = match taken {
            None => (views, lists),
            Some(rows) => {
                let places = UInt64Array::from_iter_values(rows.iter().map(|row| *row as u64));
                let expected = rows.iter().map(|row| lists[*row].clone()).collect();
                (take(&views, &places, None).unwrap(), expected)
            }
        };
        let batch = RecordBatch::try_from_iter([("c0", views)]).unwrap();
        let found = evaluate(&unshared(col("c0")), &batch).unwrap();
        prop_assert_eq!(from_arrow(&ty, found.as_ref()), expected);
    }
}

/// Columns `c0`, `c1` and so on, which do not start at the start of their buffers.
fn batch_after(before: usize, columns: &[(&HailType, &[Value])]) -> RecordBatch {
    let fields = columns.iter().enumerate();
    let fields = fields.map(|(i, (ty, _))| Field::new(format!("c{i}"), ty.arrow(), true));
    let schema = Schema::new(fields.collect::<Vec<_>>());
    let columns = columns.iter().map(|(ty, values)| {
        let first = values.first().cloned().unwrap_or(Value::NA);
        let values = [&vec![first; before][..], values].concat();
        to_arrow(ty, &values).slice(before, values.len() - before)
    });
    RecordBatch::try_new(Arc::new(schema), columns.collect()).unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Of any type, with cells that are `NA` and tiles that are.
    #[test]
    fn a_transposed_tile_has_its_rows_and_columns_exchanged(
        (is_float, tiles, before) in generated(300, |c| {
            let is_float = c.below(2) == 0;
            let ty = if is_float { HailType::Float64 } else { HailType::Int32 };
            let is_whole = c.below(2) == 0;
            let tiles: Vec<Option<Vec<Vec<Value>>>> = (0..c.below(4)).map(|_| {
                let (rows, cols) = (1 + c.below(3), 1 + c.below(3));
                let mut cell = || loop {
                    let value = values::value(c, &ty);
                    if !is_whole || value != Value::NA {
                        return value;
                    }
                };
                let tile = (0..rows).map(|_| (0..cols).map(|_| cell()).collect()).collect();
                (c.below(6) > 0).then_some(tile)
            }).collect();
            (is_float, tiles, c.below(2))
        })
    ) {
        let cell = if is_float { HailType::Float64 } else { HailType::Int32 };
        let ty = HailType::array(HailType::array(cell));
        let value = |tile: &Option<Vec<Vec<Value>>>| match tile {
            Some(rows) => Value::Array(rows.iter().cloned().map(Value::Array).collect()),
            None => Value::NA,
        };
        let turned = |tile: &Option<Vec<Vec<Value>>>| tile.as_ref().map(|rows| {
            let col = |col: usize| rows.iter().map(|row| row[col].clone()).collect();
            (0..rows[0].len()).map(col).collect()
        });
        let expected: Vec<Value> = tiles.iter().map(|tile| value(&turned(tile))).collect();
        let first = vec![Value::Array(vec![Value::Array(vec![Value::NA])]); before];
        let rows: Vec<Value> = first.into_iter().chain(tiles.iter().map(value)).collect();
        let column = to_arrow(&ty, &rows).slice(before, tiles.len());
        let schema = Schema::new(vec![Field::new("tile", ty.arrow(), true)]);
        let batch = RecordBatch::try_new(Arc::new(schema), vec![column]).unwrap();
        let found = evaluate(&transposed(col("tile")), &batch).unwrap();
        prop_assert_eq!(from_arrow(&ty, found.as_ref()), expected);
    }
}
