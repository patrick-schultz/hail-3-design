//! What is decided, acted out one coordinate at a time, gives what visiting every coordinate gives.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use proptest::prelude::*;

use crate::aggregators::{Aggregator, Groups, resolve};
use crate::combine::{Decision, InputKind, Operand, Sent, decide};
use crate::expr::{Env, Expr, FieldRef, TypedExpr, check, eval};
use crate::layout::Rows;
use crate::testing::exprs::{self, Shape};
use crate::testing::{Choices, generated, values};
use crate::types::{HailType, Name, Value, from_arrow, to_arrow};

/// Two inputs that can have nothing at a coordinate, and one that always has something.
const INPUTS: [&str; 3] = ["A", "B", "C"];

type Row = BTreeMap<FieldRef, Value>;

#[derive(Debug)]
struct Case {
    fills: Vec<BTreeMap<Name, Value>>,
    arg: Option<TypedExpr>,
    weight: Option<TypedExpr>,
    aggregator: Option<Arc<dyn Aggregator>>,
    base: Option<Name>,
    /// Whether `C` is an input.
    has_every_row: bool,
    /// What is at each coordinate, and which of the first two inputs have it.
    rows: Vec<(Row, [bool; 2])>,
}

fn env(fields: &[(FieldRef, HailType)]) -> Env {
    let mut env = Env::default();
    for (field, ty) in fields {
        env.bind(field.clone(), ty.clone(), BTreeSet::from(["r".into()]));
    }
    env
}

fn case(choices: &mut Choices) -> Case {
    let name = *choices.pick(&["", "count", "sum", "first", "allele_counts"]);
    // The rows of a base that are reduced are not those that a coordinate can be missing from.
    let bases: &[_] = match name {
        "" => &[None, None, Some("A"), Some("C")],
        _ => &[None, Some("C")],
    };
    let base = choices.pick(bases);
    let base = base.map(Name::from);
    let has_every_row = base.as_deref() == Some("C") || choices.below(2) == 0;
    let inputs = &INPUTS[..if has_every_row { 3 } else { 2 }];
    let mut fields = Vec::new();
    for input in inputs {
        for (name, ty) in [
            ("x", HailType::Int32),
            ("y", HailType::Float64),
            ("p", HailType::Bool),
            ("GT", HailType::Call),
        ] {
            fields.push((FieldRef::new(input, name), ty));
        }
    }
    let fills = INPUTS[..2].iter().map(|input| {
        let of = fields.iter().filter(|(field, _)| *field.input == **input);
        let fill = of.map(|(field, ty)| {
            // Most fills are `NA`.
            let value = match choices.below(3) {
                0 => values::exact_value(choices, ty),
                _ => Value::NA,
            };
            (field.field.clone(), value)
        });
        fill.collect()
    });
    let fills: Vec<BTreeMap<Name, Value>> = fills.collect();
    let shape = Shape {
        depth: 1 + choices.below(2),
        may_raise: false,
    };
    let env = env(&fields);
    let of = |choices: &mut Choices, ty: &HailType| {
        let made = exprs::expr(choices, &fields, ty, shape);
        check(&made, &env).expect("a generated expression type-checks")
    };
    let ty = choices
        .pick(&[HailType::Int32, HailType::Call, HailType::Bool])
        .clone();
    let (arg, aggregator) = match name {
        "" => (Some(of(choices, &ty)), None),
        "count" => (None, resolve(name, &[])),
        _ => {
            let ty = if name == "sum" {
                HailType::Int32
            } else {
                HailType::Call
            };
            (Some(of(choices, &ty)), resolve(name, &[ty]))
        }
    };
    let is_weighted = aggregator.is_some() && (arg.is_none() || choices.below(2) == 0);
    let weight = is_weighted.then(|| of(choices, &HailType::Bool));
    let rows = (0..1 + choices.below(6)).map(|_| {
        let has = [choices.below(2) == 0, choices.below(2) == 0];
        let row = fields.iter().map(|(field, ty)| {
            let input = INPUTS.iter().position(|input| **input == *field.input);
            let value = match input.filter(|i| *i < 2 && !has[*i]) {
                Some(i) => fills[i][&field.field].clone(),
                None => values::exact_value(choices, ty),
            };
            (field.clone(), value)
        });
        (row.collect(), has)
    });
    Case {
        rows: rows.collect(),
        fills,
        arg,
        weight,
        aggregator,
        base,
        has_every_row,
    }
}

impl Case {
    fn decide(&self) -> Decision {
        let sent = Sent {
            args: self.arg.as_slice(),
            weight: self.weight.as_ref(),
            aggregator: self.aggregator.as_deref(),
        };
        let names = INPUTS.map(Name::from);
        let operands = names.iter().enumerate().map(|(i, input)| Operand {
            input,
            rows: if i < 2 { Rows::Some } else { Rows::Every },
            fills: self.fills.get(i).cloned().unwrap_or_default(),
        });
        let mut operands: Vec<_> = operands.collect();
        operands.truncate(if self.has_every_row { 3 } else { 2 });
        decide(&[sent], &operands, self.base.as_ref())
    }

    /// What the aggregator gives for some of the rows.
    fn reduce(&self, aggregator: &dyn Aggregator, rows: &[&(Row, [bool; 2])]) -> Value {
        let mut state = aggregator.state();
        let column = |of: &TypedExpr| {
            let values = rows
                .iter()
                .map(|(row, _)| eval(of, &|field| row[field].clone()));
            to_arrow(of.ty(), &values.collect::<Result<Vec<_>, _>>().unwrap())
        };
        let args: Vec<_> = self.arg.iter().map(column).collect();
        let weights = self.weight.as_ref().map(column);
        let groups = vec![0; rows.len()];
        let groups = Groups::Explicit(&groups);
        state.update(&args, groups, weights.as_ref(), 1).unwrap();
        from_arrow(&aggregator.signature().result, state.finish(1).as_ref()).remove(0)
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    #[test]
    fn what_is_skipped_changes_nothing(case in generated(260, case)) {
        let decision = case.decide();
        let base = case.base.as_deref();
        // Whether there is a row for a coordinate. What has every row has this one.
        let is_visited = |has: &[bool; 2]| {
            let mut each = has.iter().zip(&decision.kinds);
            let is_there = decision.rows == Rows::Every || has.contains(&true);
            match base {
                Some("A") => has[0],
                _ => is_there && each.all(|(has, kind)| *has || *kind == InputKind::Optional),
            }
        };
        let (visited, skipped): (Vec<_>, Vec<_>) =
            case.rows.iter().partition(|(_, has)| is_visited(has));
        if let Some(aggregator) = &case.aggregator {
            let reduce = |rows: &[&(Row, [bool; 2])]| case.reduce(&**aggregator, rows);
            let every: Vec<_> = case.rows.iter().collect();
            prop_assert_eq!(reduce(&visited), reduce(&every));
            prop_assert_eq!(decision.fills[0].clone(), Some(reduce(&[])));
        } else {
            let arg = case.arg.as_ref().unwrap();
            let is_error = base == Some("A") && decision.kinds[0] == InputKind::Optional;
            for (row, _) in skipped.iter().filter(|_| !is_error) {
                let value = eval(arg, &|field| row[field].clone()).unwrap();
                prop_assert_eq!(decision.rows, Rows::Some);
                prop_assert_eq!(decision.fills[0].clone(), Some(value));
            }
        }
    }
}

/// The kinds of `A` and `B`, whether every row is there, and the fill, where both read as `fill`.
fn decided(expr: &Expr, fill: &Value, base: Option<&str>) -> (Vec<InputKind>, Rows, Option<Value>) {
    let fields: Vec<_> = INPUTS
        .iter()
        .map(|input| (FieldRef::new(input, "x"), HailType::Float64))
        .collect();
    let arg = check(expr, &env(&fields)).unwrap();
    let reads_c = arg.fields_read().iter().any(|field| *field.input == *"C");
    let case = Case {
        fills: vec![[("x".into(), fill.clone())].into(); 2],
        arg: Some(arg),
        weight: None,
        aggregator: None,
        base: base.map(Name::from),
        has_every_row: base == Some("C") || reads_c,
        rows: vec![],
    };
    let Decision {
        mut kinds,
        rows,
        fills,
    } = case.decide();
    kinds.truncate(2);
    (kinds, rows, fills[0].clone())
}

#[test]
fn an_input_is_optional_only_where_it_has_to_be() {
    use InputKind::{Optional, Required};
    let x = |input| Expr::field(input, "x");
    let (ratio, sum) = (
        Expr::apply("/", [x("A"), x("B")]),
        Expr::apply("+", [x("A"), x("B")]),
    );
    let (zero, na) = (Value::Float64(0.0), Value::NA);
    let (some, every) = (Rows::Some, Rows::Every);
    let both = |kind| vec![kind, kind];
    assert_eq!(
        decided(&ratio, &na, None),
        (both(Required), some, Some(na.clone()))
    );
    // Then it has a row wherever either has one, and what is in neither is not stored.
    assert_eq!(
        decided(&sum, &zero, None),
        (both(Optional), some, Some(zero.clone()))
    );
    // The rows are those of C, so each of them has a value.
    assert_eq!(
        decided(&sum, &na, Some("C")),
        (both(Optional), every, Some(na.clone()))
    );
    // Nothing is the same for every row that A does not have.
    let of_c = Expr::apply("+", [x("A"), x("C")]);
    let (kinds, rows, fill) = decided(&of_c, &zero, None);
    assert_eq!((kinds[0], rows, fill), (Optional, every, None));
}

/// Whether `A` has to have something for a weight to count, where it reads as `NA`.
#[test]
fn a_weight_can_count_nothing_without_being_one_value() {
    let bools = INPUTS.map(|input| (FieldRef::new(input, "p"), HailType::Bool));
    let p = |input| Expr::field(input, "p");
    let kind = |weight: Expr| {
        let case = Case {
            fills: vec![[("p".into(), Value::NA)].into(); 2],
            arg: None,
            weight: Some(check(&weight, &env(&bools)).unwrap()),
            aggregator: resolve("count", &[]),
            base: None,
            has_every_row: true,
            rows: vec![],
        };
        case.decide().kinds[0]
    };
    let both = Expr::apply("&", [p("A"), p("C")]);
    assert_eq!(kind(both.clone()), InputKind::Required);
    let either = Expr::apply("|", [p("A"), p("C")]);
    assert_eq!(kind(either), InputKind::Optional);
    let twice = Expr::apply("|", [both, p("A")]);
    assert_eq!(kind(twice), InputKind::Required);
}
