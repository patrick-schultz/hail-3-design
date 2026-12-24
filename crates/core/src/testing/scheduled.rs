//! Scheduled programs over the small dataset: the tracer's pipeline, and generated ones.

use super::exprs::{self, Shape};
use super::frames::{Dataset, term, weighted};
use super::{Choices, values};
use crate::expr::{Expr, FieldRef};
use crate::frames::{
    Body, Dimension, FieldType, Frame, Places, ReadPart, Scheduled, ScheduledAction,
    ScheduledInput, ScheduledOutput, ScheduledStatement, Subscript, THIS, Term,
};
use crate::types::{HailType, Name, Value};

/// The dimension of a role, in either bracket.
pub fn dimension(frame: &Scheduled, role: &str) -> Dimension {
    let top = frame.top().iter().map(|top| (&top.role, &top.dimension));
    let fields = frame.fields().iter();
    let nested = fields.flat_map(|field| field.nested.iter().map(|(role, d)| (role, d)));
    let mut roles = top.chain(nested);
    let found = roles.find(|(name, _)| ***name == *role);
    found.expect("the frame has the role").1.clone()
}

pub fn read_at<const N: usize>(
    name: &str,
    frame: &Scheduled,
    at: [(&str, &str); N],
) -> ScheduledInput {
    ScheduledInput {
        name: name.into(),
        frame: frame.clone(),
        at: at
            .into_iter()
            .map(|(role, var)| (role.into(), var.into()))
            .collect(),
    }
}

pub fn output<const N: usize>(
    name: &str,
    nested: [(&str, &str); N],
    aggregator: Option<&str>,
    body: Body<Expr>,
) -> ScheduledOutput<Expr> {
    ScheduledOutput {
        name: name.into(),
        nested: nested
            .into_iter()
            .map(|(role, var)| (role.into(), var.into()))
            .collect(),
        aggregator: aggregator.map(Name::from),
        body,
    }
}

/// A statement whose variables are over the dimensions its inputs have.
pub fn statement<const V: usize, const T: usize>(
    extends: Option<&str>,
    vars: [&str; V],
    inputs: Vec<ScheduledInput>,
    top: [(&str, &str); T],
    outputs: Vec<ScheduledOutput<Expr>>,
) -> ScheduledStatement<Expr> {
    let over = |var: &str| {
        let roles = inputs
            .iter()
            .flat_map(|input| input.at.iter().map(move |at| (input, at)));
        let mut read = roles.filter(|(_, (_, at))| ***at == *var);
        let (input, (role, _)) = read.next().expect("an input is read at every variable");
        dimension(&input.frame, role)
    };
    ScheduledStatement {
        extends: extends.map(Name::from),
        vars: vars.iter().map(|var| ((*var).into(), over(var))).collect(),
        inputs,
        top: top
            .into_iter()
            .map(|(role, var)| (role.into(), var.into()))
            .collect(),
        outputs,
    }
}

fn part<const N: usize>(frame: &Frame, fields: &[&str], nested: [(&str, Places); N]) -> ReadPart {
    ReadPart {
        frame: frame.clone(),
        fields: fields.iter().map(|&field| field.into()).collect(),
        nested: nested
            .into_iter()
            .map(|(role, places)| (role.into(), places))
            .collect(),
    }
}

/// A copy of a field, or of an index field.
fn copy(input: &str, frame: &Scheduled, field: &str) -> Body<Expr> {
    match frame.field(field).expect("the frame has the field").ty {
        FieldType::Value(_) => term([Expr::field(input, field)]),
        FieldType::Index(_) => Body::Index(Subscript::Through(FieldRef::new(input, field))),
    }
}

/// The pipeline the tracer starts from, scheduled by hand:
///
/// ```python
/// mt = mt.filter_cols(mt.pop == 'EUR')
/// mt = mt.filter_rows(mt.AF > min_af)
/// mt = mt.annotate_rows(cr = hl.agg.fraction(hl.is_defined(mt.GT)))
/// mt = mt.filter_rows(mt.cr > min_cr)
/// mt = mt.annotate_cols(dp = hl.agg.mean(mt.DP))
/// ```
///
/// Returns what collects `mt.rows()` and `mt.cols()`.
///
/// # Panics
///
/// If the frames do not have the fields this reads.
pub fn tracer(
    [rows, cols, entries]: [&Frame; 3],
    min_af: f64,
    min_cr: f64,
) -> (ScheduledAction, ScheduledAction) {
    let float = |x| Expr::Literal(HailType::Float64, x);
    let eur = Expr::Literal(HailType::Str, Value::Str("EUR".into()));
    let built = |statement| Scheduled::statement(statement).expect("a well-typed statement");

    let c = Scheduled::read(&["col"], vec![part(cols, &["s", "pop"], [])]).expect("stored");
    let is_eur = Expr::apply("==", [Expr::field(THIS, "pop"), eur]);
    let c1 = c.compact(&is_eur, "up_c").expect("a filter");
    let k = built(statement(
        None,
        ["c1"],
        vec![read_at("C1", &c1, [("col", "c1")])],
        [],
        ["s", "up_c"]
            .map(|field| output(field, [("col", "c1")], None, copy("C1", &c1, field)))
            .into(),
    ))
    .materialize();
    let kept = Places::At {
        frame: k.clone(),
        field: "up_c".into(),
    };
    let f0 = Scheduled::read(
        &["row"],
        vec![
            part(rows, &["rid", "AF"], []),
            part(entries, &["GT", "DP"], [("col", kept)]),
        ],
    )
    .expect("stored");
    let common = Expr::apply(
        ">",
        [Expr::field(THIS, "AF"), float(Value::Float64(min_af))],
    );
    let f1 = f0.compact(&common, "up_r").expect("a filter");

    // A fraction is two counts and a map.
    let called = Expr::apply("is_defined", [Expr::field("F", "GT")]);
    let f2 = built(statement(
        Some("F"),
        ["r1", "c1"],
        vec![read_at("F", &f1, [("row", "r1"), ("col", "c1")])],
        [("row", "r1")],
        vec![
            output("n", [], Some("count"), term([])),
            output("called", [], Some("count"), weighted([], called)),
        ],
    ));
    let none = Expr::Literal(HailType::Int64, Value::Int64(0));
    let fraction = Expr::if_else(
        Expr::apply("==", [Expr::field("F", "n"), none]),
        float(Value::NA),
        Expr::apply("/", [Expr::field("F", "called"), Expr::field("F", "n")]),
    );
    let f3 = built(statement(
        Some("F"),
        ["r1"],
        vec![read_at("F", &f2, [("row", "r1")])],
        [("row", "r1")],
        vec![output("cr", [], None, term([fraction]))],
    ));
    let well_called = Expr::apply(
        ">",
        [Expr::field(THIS, "cr"), float(Value::Float64(min_cr))],
    );
    let f4 = f3.compact(&well_called, "up_r1").expect("a filter");

    let out_rows = built(statement(
        None,
        ["r2"],
        vec![read_at("F", &f4, [("row", "r2")])],
        [("row", "r2")],
        ["rid", "cr"]
            .map(|field| output(field, [], None, copy("F", &f4, field)))
            .into(),
    ));
    let s = built(statement(
        None,
        ["r2", "c1"],
        vec![read_at("F", &f4, [("row", "r2"), ("col", "c1")])],
        [],
        vec![output(
            "dp",
            [("col", "c1")],
            Some("mean"),
            term([Expr::field("F", "DP")]),
        )],
    ));
    let out_cols = built(statement(
        None,
        ["c1"],
        vec![
            read_at("K", &k, [("col", "c1")]),
            read_at("S", &s, [("col", "c1")]),
        ],
        [("col", "c1")],
        vec![
            output("s", [], None, copy("K", &k, "s")),
            output("dp", [], None, copy("S", &s, "dp")),
        ],
    ));
    (
        ScheduledAction::Collect(out_rows),
        ScheduledAction::Collect(out_cols),
    )
}

const SHAPE: Shape = Shape {
    depth: 2,
    may_raise: false,
};

/// The fields an expression can read, if each role of theirs is one of `roles`.
fn readable(input: &str, frame: &Scheduled, nested: &[&str]) -> Vec<(FieldRef, HailType)> {
    let fields = frame.fields().iter();
    fields
        .filter(|field| {
            field
                .nested
                .iter()
                .all(|(role, _)| nested.contains(&role.as_ref()))
        })
        .filter_map(|field| {
            Some((
                FieldRef::new(input, &field.name),
                field.value_type()?.clone(),
            ))
        })
        .collect()
}

/// Outputs of a statement that computes a value at each combination, or combines them.
fn outputs<const N: usize>(
    choices: &mut Choices,
    prefix: &str,
    fields: &[(FieldRef, HailType)],
    nested: [(&str, &str); N],
    combines: bool,
) -> Vec<ScheduledOutput<Expr>> {
    let count = 1 + choices.below(2);
    let one = |i| {
        let name = format!("{prefix}{i}");
        if !combines {
            let ty = if fields.is_empty() || choices.below(3) == 0 {
                values::hail_type(choices, 0)
            } else {
                choices.pick(fields).1.clone()
            };
            let value = exprs::expr(choices, fields, &ty, SHAPE);
            return output(&name, nested, None, term([value]));
        }
        let numbers = [HailType::Int32, HailType::Float64, HailType::Int64];
        let (aggregator, args) = if choices.below(3) == 0 {
            ("count", vec![])
        } else {
            let name = *choices.pick(&["sum", "mean"]);
            let ty = choices.pick(&numbers).clone();
            (name, vec![exprs::expr(choices, fields, &ty, SHAPE)])
        };
        let weight =
            (choices.below(2) == 1).then(|| exprs::expr(choices, fields, &HailType::Bool, SHAPE));
        output(
            &name,
            nested,
            Some(aggregator),
            Body::Term(Term { args, weight }),
        )
    };
    (0..count).map(one).collect()
}

fn built(statement: ScheduledStatement<Expr>) -> Scheduled {
    Scheduled::statement(statement).expect("a well-typed statement")
}

/// The frame with some of its rows dropped, some of the time.
fn filtered(choices: &mut Choices, frame: &Scheduled, one_in: usize) -> Scheduled {
    if choices.below(one_in) != 1 {
        return frame.clone();
    }
    let keep = exprs::expr(choices, &readable(THIS, frame, &[]), &HailType::Bool, SHAPE);
    let index = format!("up{}", frame.fields().len());
    frame.compact(&keep, &index).expect("a well-typed filter")
}

/// A program of the forms that are built: small column fields, one pass over the entries that grows
/// and is filtered, and one of several endings.
///
/// # Panics
///
/// If it is not well typed, which would be a mistake here.
pub fn scheduled_action(choices: &mut Choices, dataset: &Dataset) -> ScheduledAction {
    let every =
        |frame: &Frame| -> Vec<Name> { frame.fields().map(|(name, _)| name.clone()).collect() };
    let all = |frame: &Frame, nested| ReadPart {
        frame: frame.clone(),
        fields: every(frame),
        nested,
    };
    let c = Scheduled::read(&["col"], vec![all(&dataset.cols, vec![])]).expect("stored");
    let c1 = filtered(choices, &c, 2);
    let index = c1
        .fields()
        .iter()
        .find(|field| field.value_type().is_none());
    let index = index.map(|field| field.name.clone());
    // The columns as lists, with the place of each in the stored entries.
    let mut lists: Vec<_> = c1
        .fields()
        .iter()
        .map(|field| {
            output(
                &field.name,
                [("col", "c")],
                None,
                copy("C", &c1, &field.name),
            )
        })
        .collect();
    if index.is_none() {
        let own = Body::Index(Subscript::Var("c".into()));
        lists.push(output("at", [("col", "c")], None, own));
    }
    lists.extend(outputs(
        choices,
        "k",
        &readable("C", &c1, &[]),
        [("col", "c")],
        false,
    ));
    // And a few single values.
    if choices.below(2) == 1 {
        let totals = outputs(choices, "t", &readable("C", &c1, &[]), [], true);
        lists.extend(totals);
    }
    let k = built(statement(
        None,
        ["c"],
        vec![read_at("C", &c1, [("col", "c")])],
        [],
        lists,
    ))
    .materialize();
    let places = if index.is_none() && choices.below(2) == 0 {
        Places::Every(dataset.extent("col"))
    } else {
        Places::At {
            frame: k.clone(),
            field: index.unwrap_or_else(|| "at".into()),
        }
    };
    let parts = vec![
        all(&dataset.rows, vec![]),
        all(&dataset.entries, vec![("col".into(), places)]),
    ];
    let mut f = Scheduled::read(&["row"], parts).expect("stored");

    for step in 0..choices.below(5) {
        f = filtered(choices, &f, 3);
        let over_c = choices.below(4) != 0;
        let nested: &[&str] = if over_c { &["col"] } else { &[] };
        let mut inputs = vec![if over_c {
            read_at("F", &f, [("row", "r"), ("col", "c")])
        } else {
            read_at("F", &f, [("row", "r")])
        }];
        let mut fields = readable("F", &f, nested);
        if over_c && choices.below(2) == 1 {
            inputs.push(read_at("K", &k, [("col", "c")]));
            fields.extend(readable("K", &k, nested));
        }
        let combines = choices.below(2) == 1;
        let prefix = format!("f{step}_");
        let new = match (over_c, combines) {
            (true, false) => outputs(choices, &prefix, &fields, [("col", "c")], false),
            (true, true) if choices.below(4) == 1 => {
                outputs(choices, &prefix, &fields, [("col", "c")], true)
            }
            _ => outputs(choices, &prefix, &fields, [], combines),
        };
        let top = [("row", "r")];
        f = built(if over_c {
            statement(Some("F"), ["r", "c"], inputs, top, new)
        } else {
            statement(Some("F"), ["r"], inputs, top, new)
        });
    }
    f = filtered(choices, &f, 2);
    ScheduledAction::Collect(ending(choices, &f, &k, &c))
}

fn ending(choices: &mut Choices, f: &Scheduled, k: &Scheduled, c: &Scheduled) -> Scheduled {
    let rows = || read_at("F", f, [("row", "r")]);
    let entries = || read_at("F", f, [("row", "r"), ("col", "c")]);
    let on_rows = readable("F", f, &[]);
    let on_entries = readable("F", f, &["col"]);
    let row = [("row", "r")];
    match choices.below(8) {
        // mt.rows()
        0 => built(statement(
            None,
            ["r"],
            vec![rows()],
            row,
            outputs(choices, "x", &on_rows, [], false),
        )),
        // Entries as lists, and one row for each.
        1 => {
            let new = outputs(choices, "x", &on_entries, [("col", "c")], false);
            built(statement(None, ["r", "c"], vec![entries()], row, new))
        }
        2 => {
            let new = outputs(choices, "x", &on_entries, [], false);
            let top = [("row", "r"), ("col", "c")];
            built(statement(None, ["r", "c"], vec![entries()], top, new))
        }
        // mt.aggregate_rows() and mt.aggregate_entries()
        3 => built(statement(
            None,
            ["r"],
            vec![rows()],
            [],
            outputs(choices, "x", &on_rows, [], true),
        )),
        4 => {
            let new = outputs(choices, "x", &on_entries, [], true);
            built(statement(None, ["r", "c"], vec![entries()], [], new))
        }
        // Row fields as lists, and back.
        5 => {
            let new = outputs(choices, "p", &on_rows, [("row", "r")], false);
            let mut packed = built(statement(None, ["r"], vec![rows()], [], new));
            if choices.below(2) == 1 {
                packed = packed.materialize();
            }
            let lists = readable("P", &packed, &["row"]);
            let new = outputs(choices, "x", &lists, [], false);
            built(statement(
                None,
                ["r"],
                vec![read_at("P", &packed, row)],
                row,
                new,
            ))
        }
        // One element of a small list for each row.
        6 if dimension(c, "col") == dimension(k, "col") => {
            let mut fields = readable("C", c, &[]);
            fields.extend(readable("K", k, &["col"]));
            let new = outputs(choices, "x", &fields, [], false);
            let at = [("col", "c")];
            let inputs = vec![read_at("C", c, at), read_at("K", k, at)];
            built(statement(None, ["c"], inputs, at, new))
        }
        // mt.cols()
        _ => {
            let mut inputs = vec![entries()];
            let mut fields = on_entries;
            if choices.below(3) == 1 {
                inputs.push(read_at("K", k, [("col", "c")]));
                fields.extend(readable("K", k, &["col"]));
            }
            let new = outputs(choices, "s", &fields, [("col", "c")], true);
            let reduced = built(statement(None, ["r", "c"], inputs, [], new));
            let mut fields = readable("S", &reduced, &["col"]);
            fields.extend(readable("K", k, &["col"]));
            let col = [("col", "c")];
            let inputs = vec![read_at("K", k, col), read_at("S", &reduced, col)];
            let new = outputs(choices, "x", &fields, [], false);
            built(statement(None, ["c"], inputs, col, new))
        }
    }
}
