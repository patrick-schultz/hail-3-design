//! Generated scheduled programs over the small dataset, and what they are written with.

use std::collections::BTreeMap;

use super::exprs::{self, Shape};
use super::frames::{Dataset, sort_key, term};
use super::{Choices, values};
use crate::expr::{Expr, FieldRef};
use crate::frames::{
    Body, Dimension, FieldType, Frame, FrameError, Lookup, Places, ReadPart, Scheduled,
    ScheduledAction, ScheduledBody, ScheduledInput, ScheduledOutput, ScheduledStatement,
    ScheduledSubscript, Subscript, THIS, Target, Term,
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
            .map(|(role, var)| (role.into(), ScheduledSubscript::Var(var.into())))
            .collect(),
    }
}

pub fn output<const N: usize>(
    name: &str,
    nested: [(&str, &str); N],
    aggregator: Option<&str>,
    body: impl Into<ScheduledBody<Expr>>,
) -> ScheduledOutput<Expr> {
    ScheduledOutput {
        name: name.into(),
        nested: nested
            .into_iter()
            .map(|(role, var)| (role.into(), var.into()))
            .collect(),
        aggregator: aggregator.map(Name::from),
        body: body.into(),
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
        let mut read = roles.filter(|(_, (_, at))| **at == ScheduledSubscript::Var(var.into()));
        let (input, (role, _)) = read.next().expect("an input is read at every variable");
        dimension(&input.frame, role)
    };
    ScheduledStatement {
        extends: extends.map(Name::from),
        vars: vars.iter().map(|var| ((*var).into(), over(var))).collect(),
        inputs,
        top: top
            .into_iter()
            .map(|(role, var)| (role.into(), Target::Var(var.into())))
            .collect(),
        outputs,
    }
}

/// A copy of a field, or of an index field.
fn copy(input: &str, frame: &Scheduled, field: &str) -> Body<Expr> {
    match frame.field(field).expect("the frame has the field").ty {
        FieldType::Value(_) => term([Expr::field(input, field)]),
        FieldType::Index(_) => Body::Index(Subscript::Through(FieldRef::new(input, field))),
    }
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
            Body::Term(Term {
                weight,
                ..Term::of(args)
            }),
        )
    };
    (0..count).map(one).collect()
}

/// The frame of a statement, without the inputs and the subscripts that its lines turn out not to need. What
/// turns out to count one thing, which is an error, sums ones.
///
/// # Errors
///
/// What else is wrong with it.
pub fn of_needed(mut statement: ScheduledStatement<Expr>) -> Result<Scheduled, FrameError> {
    loop {
        match Scheduled::statement(statement.clone()) {
            Err(FrameError::InputNotRead(name)) => {
                statement.inputs.retain(|input| input.name != name);
                // What goes through it is not needed either.
                for input in &mut statement.inputs {
                    input.at.retain(|_, at| {
                        !matches!(at, ScheduledSubscript::Through(field) if field.input == name)
                    });
                }
            }
            Err(FrameError::SubscriptNotRead { input: name, role }) => {
                let mut inputs = statement.inputs.iter_mut();
                let input = inputs.find(|input| input.name == name);
                input.expect("the error names an input").at.remove(&role);
            }
            Err(FrameError::CountsOne(name)) => {
                let mut outputs = statement.outputs.iter_mut();
                let output = outputs.find(|output| output.name == name);
                let output = output.expect("the error names an output");
                output.aggregator = Some("sum".into());
                if let ScheduledBody::Term(term) = &mut output.body {
                    term.args = vec![Expr::Literal(HailType::Int64, Value::Int64(1))];
                }
            }
            found => return found,
        }
    }
}

fn built(statement: ScheduledStatement<Expr>) -> Scheduled {
    of_needed(statement).expect("a well-typed statement")
}

/// The frame with some of its rows dropped, some of the time.
fn filtered(choices: &mut Choices, frame: &Scheduled, one_in: usize) -> Scheduled {
    if choices.below(one_in) != 1 {
        return frame.clone();
    }
    let keep = exprs::expr(choices, &readable(THIS, frame, &[]), &HailType::Bool, SHAPE);
    let index = format!("up{}", frame.fields().len());
    frame.filter(&keep, &index).expect("a well-typed filter")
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
    let mut c1 = filtered(choices, &c, 2);
    if choices.one_in(4) {
        let fields = readable(THIS, &c1, &[]).into_iter();
        let fields: Vec<_> = fields.map(|(field, ty)| (field.field, ty)).collect();
        let by = sort_key(choices, &fields);
        c1 = c1.sort(&by, "up").expect("fields that can be sorted");
    }
    // The first index field is the one into the stored columns.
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
            of: dataset.extent("col"),
        }
    };
    let parts = vec![
        all(&dataset.rows, vec![]),
        all(&dataset.entries, vec![("col".into(), places)]),
    ];
    let mut f = Scheduled::read(&["row"], parts).expect("stored");

    let g = kept(choices, &c);
    let t = table(choices, dataset);
    let s = filtered(choices, &sites(dataset), 3);
    for step in 0..choices.below(5) {
        f = filtered(choices, &f, 3);
        if dimension(&f, "col") == dimension(&c, "col") && choices.one_in(3) {
            f = gathered(choices, &f, &g, &format!("g{step}_"));
            continue;
        }
        if choices.one_in(4) {
            f = looked_up(choices, &f, &k, &t, &format!("t{step}_"));
            continue;
        }
        if choices.one_in(5) {
            let key = dataset.sites.unique_key().expect("no two are the same");
            f = joined(choices, &f, &s, &key, &format!("s{step}_"));
            continue;
        }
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
    for step in 0..choices.below(3) {
        f = grouped(choices, &f, &format!("n{step}_"));
        f = filtered(choices, &f, 3);
    }
    ScheduledAction::Collect(ending(choices, &f, &k, &c))
}

/// The dataset's table as lists over the role `t`, perhaps without some of its rows.
fn table(choices: &mut Choices, dataset: &Dataset) -> Scheduled {
    let fields = dataset.table.fields();
    let part = ReadPart {
        frame: dataset.table.clone(),
        fields: fields.map(|(name, _)| name.clone()).collect(),
        nested: vec![],
    };
    let table = Scheduled::read(&["row"], vec![part]).expect("stored");
    let table = filtered(choices, &table, 3);
    let fields = table.fields().iter();
    // The key can have another name.
    let name = if choices.below(2) == 1 { "key" } else { "name" };
    let lists = fields.map(|field| {
        let to = if *field.name == *"name" {
            name
        } else {
            &field.name
        };
        output(to, [("t", "t")], None, copy("T", &table, &field.name))
    });
    let lists = lists.collect();
    let inputs = vec![read_at("T", &table, [("row", "t")])];
    built(statement(None, ["t"], inputs, [], lists)).materialize()
}

/// The rows with more fields, from what is found in the table for each row, or for each column.
fn looked_up(
    choices: &mut Choices,
    f: &Scheduled,
    k: &Scheduled,
    t: &Scheduled,
    prefix: &str,
) -> Scheduled {
    let key = ["key", "name"]
        .into_iter()
        .find(|name| t.field(name).is_some());
    let key = FieldRef::new("T", key.expect("one of the two"));
    let found = |input: &str, field: &str| {
        ScheduledBody::Lookup(Lookup {
            at: vec![FieldRef::new(input, field)],
            key: vec![key.clone()],
        })
    };
    let (top, at) = ([("row", "r")], format!("{prefix}at"));
    let table = |at: BTreeMap<Name, ScheduledSubscript>| ScheduledInput {
        name: "T".into(),
        frame: t.clone(),
        at,
    };
    let through = |input: &str, at: &str| {
        let through = ScheduledSubscript::Through(FieldRef::new(input, at));
        table([("t".into(), through)].into())
    };
    let whole = table(BTreeMap::new());
    let field = *choices.pick(&["s", "pop"]);
    let of_cols = [("col", "c")];
    let same_cols = dimension(f, "col") == dimension(k, "col");
    if same_cols && choices.below(2) == 1 {
        let new = output("at", of_cols, None, found("K", field));
        let inputs = vec![read_at("K", k, of_cols), whole];
        let cols = built(statement(None, ["c"], inputs, [], vec![new])).materialize();
        let inputs = vec![
            read_at("F", f, [("row", "r"), ("col", "c")]),
            read_at("L", &cols, of_cols),
            through("L", "at"),
        ];
        let mut fields = readable("F", f, &["col"]);
        fields.extend(readable("T", t, &["t"]));
        let new = match choices.below(3) {
            0 => outputs(choices, prefix, &fields, of_cols, false),
            1 => outputs(choices, prefix, &fields, of_cols, true),
            _ => outputs(choices, prefix, &fields, [], true),
        };
        return built(statement(Some("F"), ["r", "c"], inputs, top, new));
    }
    // An index field of the rows.
    let new = output(&at, [], None, found("F", "gene"));
    let inputs = vec![read_at("F", f, top), whole];
    let f = built(statement(Some("F"), ["r"], inputs, top, vec![new]));
    let mut fields = readable("F", &f, &[]);
    fields.extend(readable("T", t, &["t"]));
    let new = outputs(choices, prefix, &fields, [], false);
    let inputs = vec![read_at("F", &f, top), through("F", &at)];
    built(statement(Some("F"), ["r"], inputs, top, new))
}

/// The dataset's sites, as rows.
pub fn sites(dataset: &Dataset) -> Scheduled {
    let fields = dataset.sites.fields();
    let part = ReadPart {
        frame: dataset.sites.clone(),
        fields: fields.map(|(name, _)| name.clone()).collect(),
        nested: vec![],
    };
    Scheduled::read(&["row"], vec![part]).expect("stored")
}

/// The rows of `s` that are found by these fields of an input.
pub fn found_by(s: &Scheduled, asked: Vec<FieldRef>, key: &[&str]) -> ScheduledInput {
    let lookup = Lookup {
        at: asked,
        key: key.iter().map(|name| FieldRef::new("S", name)).collect(),
    };
    ScheduledInput {
        name: "S".into(),
        frame: s.clone(),
        at: [("row".into(), ScheduledSubscript::Lookup(lookup))].into(),
    }
}

/// The rows with more fields, from the row of the sites that is found for each.
fn joined(
    choices: &mut Choices,
    f: &Scheduled,
    s: &Scheduled,
    key: &[(Name, HailType)],
    prefix: &str,
) -> Scheduled {
    let on_rows = readable("F", f, &[]);
    let asked = key.iter().map(|(_, ty)| {
        let of_type: Vec<_> = on_rows.iter().filter(|(_, other)| other == ty).collect();
        choices.pick(&of_type).0.clone()
    });
    let asked = asked.collect();
    let key: Vec<&str> = key.iter().map(|(name, _)| &**name).collect();
    let sites = found_by(s, asked, &key);
    let (row, col) = (("row", "r"), ("col", "c"));
    let of_sites = readable("S", s, &[]);
    if choices.below(2) == 1 {
        let fields = [on_rows, of_sites].concat();
        let new = outputs(choices, prefix, &fields, [], false);
        let inputs = vec![read_at("F", f, [row]), sites];
        return built(statement(Some("F"), ["r"], inputs, [row], new));
    }
    let fields = [readable("F", f, &["col"]), of_sites].concat();
    let new = match choices.below(3) {
        0 => outputs(choices, prefix, &fields, [col], false),
        1 => outputs(choices, prefix, &fields, [col], true),
        _ => outputs(choices, prefix, &fields, [], true),
    };
    let inputs = vec![read_at("F", f, [row, col]), sites];
    built(statement(Some("F"), ["r", "c"], inputs, [row], new))
}

/// The groups of the rows by one or two of their fields, with aggregates over the rows of each.
fn grouped(choices: &mut Choices, f: &Scheduled, prefix: &str) -> Scheduled {
    let on_rows = readable("F", f, &[]);
    let fields = on_rows.iter().filter(|(_, ty)| ty.is_sortable());
    let mut fields: Vec<&FieldRef> = fields.map(|(field, _)| field).collect();
    let count = 1 + choices.below(2);
    let key = (0..count.min(fields.len())).map(|i| {
        let by = fields.remove(choices.below(fields.len())).clone();
        let own = choices.below(2) == 1;
        let name = if own {
            by.field.clone()
        } else {
            format!("{prefix}k{i}").into()
        };
        (name, by)
    });
    let key = Target::Group(key.collect());
    let entries = readable("F", f, &["col"]);
    let col = ("col", "c");
    let mut new = outputs(choices, prefix, &entries, [col], true);
    if choices.below(2) == 1 {
        new.extend(outputs(
            choices,
            &format!("{prefix}one"),
            &entries,
            [],
            true,
        ));
    }
    let inputs = vec![read_at("F", f, [("row", "r"), col])];
    let mut groups = statement(None, ["r", "c"], inputs, [], new);
    groups.top.push(("row".into(), key));
    built(groups)
}

/// Some of the stored columns, perhaps in another order, as lists over the role `kept`. The index
/// field `at` is into the stored columns.
fn kept(choices: &mut Choices, c: &Scheduled) -> Scheduled {
    let some = if choices.below(2) == 1 {
        c.sort(&["pop".into()], "at").expect("a string")
    } else {
        let keep = exprs::expr(choices, &readable(THIS, c, &[]), &HailType::Bool, SHAPE);
        c.filter(&keep, "at").expect("a well-typed filter")
    };
    let fields = some.fields().iter();
    let lists = fields.map(|field| {
        let value = copy("C", &some, &field.name);
        output(&field.name, [("kept", "d")], None, value)
    });
    let lists = lists.collect();
    let inputs = vec![read_at("C", &some, [("col", "d")])];
    built(statement(None, ["d"], inputs, [], lists)).materialize()
}

/// The rows with more fields, computed from the entries at the columns of `g`.
fn gathered(choices: &mut Choices, f: &Scheduled, g: &Scheduled, prefix: &str) -> Scheduled {
    let mut rows = read_at("F", f, [("row", "r")]);
    let at = ScheduledSubscript::Through(FieldRef::new("G", "at"));
    rows.at.insert("col".into(), at);
    let mut nested = f.fields().iter().flat_map(|field| &field.nested);
    if nested.any(|(role, _)| **role == *"kept") {
        let var = ScheduledSubscript::Var("d".into());
        rows.at.insert("kept".into(), var);
    }
    let mut fields = readable("F", f, &["col", "kept"]);
    fields.extend(readable("G", g, &["kept"]));
    let new = match choices.below(3) {
        0 => outputs(choices, prefix, &fields, [("kept", "d")], false),
        1 => outputs(choices, prefix, &fields, [("kept", "d")], true),
        _ => outputs(choices, prefix, &fields, [], true),
    };
    let inputs = vec![rows, read_at("G", g, [("kept", "d")])];
    let top = [("row", "r")];
    built(statement(Some("F"), ["r", "d"], inputs, top, new))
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
