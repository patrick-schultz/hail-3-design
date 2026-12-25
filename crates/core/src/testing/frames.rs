//! Statements written by hand in little space, a small dataset, and generated programs over it.

use std::collections::BTreeMap;

use crate::expr::{Expr, FieldRef};
use crate::frames::{
    Action, Body, Branch, Clause, Dimension, DimensionKind, FieldType, Frame, Input, Key, SourceId,
    Statement, Subscript, THIS, Term,
};
use crate::model::{ModelField, ModelFrame};
use crate::schedule::Metadata;
use crate::types::{HailType, Name, Value};

use super::exprs::{self, Shape};
use super::{Choices, values};

pub fn var(name: &str) -> Subscript {
    Subscript::Var(name.into())
}

/// An index field of an input, as a subscript.
pub fn through(input: &str, field: &str) -> Subscript {
    Subscript::Through(FieldRef::new(input, field))
}

pub fn at<const N: usize>(subscripts: [(&str, Subscript); N]) -> BTreeMap<Name, Subscript> {
    subscripts
        .into_iter()
        .map(|(role, subscript)| (role.into(), subscript))
        .collect()
}

pub fn input<const N: usize>(name: &str, frame: &Frame, on: [(&str, Subscript); N]) -> Input {
    Input {
        name: name.into(),
        frame: frame.clone(),
        at: at(on),
    }
}

/// The dimension of one role of a frame.
pub fn dimension(frame: &Frame, role: &str) -> Dimension {
    frame.roles()[role].clone()
}

/// A statement with one branch. A variable that `to` does not use is reduced, in the order given.
pub fn statement<const V: usize, const O: usize>(
    vars: [(&str, Dimension); V],
    inputs: Vec<Input>,
    to: BTreeMap<Name, Subscript>,
    outputs: [(&str, Option<&str>, Body<Expr>); O],
) -> Statement<Expr> {
    let clauses = vars
        .iter()
        .filter(|(name, _)| !to.values().any(|at| uses(&inputs, at, name)))
        .map(|(name, _)| ((*name).into(), Clause::Reduce))
        .collect();
    let (outputs, values) = outputs
        .into_iter()
        .map(|(name, aggregator, term)| ((name.into(), aggregator.map(Name::from)), term))
        .unzip();
    Statement {
        branches: vec![Branch {
            vars: vars
                .into_iter()
                .map(|(name, dimension)| (name.into(), dimension))
                .collect(),
            inputs,
            clauses,
            values,
            to,
        }],
        outputs,
    }
}

fn uses(inputs: &[Input], subscript: &Subscript, var: &str) -> bool {
    match subscript {
        Subscript::Var(name) => name.as_ref() == var,
        Subscript::Through(field) => inputs
            .iter()
            .filter(|input| input.name == field.input)
            .any(|input| input.at.values().any(|at| uses(inputs, at, var))),
    }
}

/// A value for an output, with no weight.
pub fn term(args: impl Into<Vec<Expr>>) -> Body<Expr> {
    Body::Term(Term {
        args: args.into(),
        weight: None,
    })
}

pub fn weighted(args: impl Into<Vec<Expr>>, weight: Expr) -> Body<Expr> {
    Body::Term(Term {
        args: args.into(),
        weight: Some(weight),
    })
}

/// A dense stored dataset of a few rows and columns, with its values.
#[derive(Clone, Debug)]
pub struct Dataset {
    pub rows: Frame,
    pub cols: Frame,
    pub entries: Frame,
    data: BTreeMap<Name, ModelFrame>,
}

impl Dataset {
    /// The number of rows, or of columns.
    pub fn extent(&self, role: &str) -> usize {
        self.data["E"].extents[role]
    }

    /// The values of a stored frame, as [`eval`](crate::model::eval) asks for them.
    pub fn read(&self, _: &SourceId, frame: &Name) -> ModelFrame {
        self.data[frame].clone()
    }
}

impl Metadata for Dataset {
    fn coordinates(&self, dimension: &Dimension) -> usize {
        let mut roles = self.entries.roles().iter();
        let role = roles.find(|(_, other)| *other == dimension);
        self.extent(role.expect("a dimension of the dataset").0)
    }

    fn is_in_lists(&self, dimension: &Dimension) -> bool {
        self.entries.roles()["col"] == *dimension
    }
}

/// A dataset with up to 5 rows and 5 columns, either of which may be 0. Every float is a small
/// multiple of 1/4, so sums are exact.
pub fn dataset(choices: &mut Choices) -> Dataset {
    let source = SourceId {
        path: "mt".into(),
        version: "1".into(),
    };
    let row_kind = DimensionKind::Discrete {
        key: Key::Fields(vec!["rid".into()]),
        ties: false,
    };
    let col_kind = DimensionKind::Discrete {
        key: Key::None,
        ties: false,
    };
    let row = Dimension::read(&source, "row", row_kind);
    let col = Dimension::read(&source, "col", col_kind);
    let (rows, cols) = (choices.below(6), choices.below(6));

    let mut data = BTreeMap::new();
    let mut frame = |name: &str, roles: Vec<(&str, &Dimension, usize)>, fields: Vec<(&str, _)>| {
        let extents: BTreeMap<Name, usize> = roles
            .iter()
            .map(|(role, _, extent)| ((*role).into(), *extent))
            .collect();
        let cells: usize = extents.values().product();
        let values = fields
            .iter()
            .map(|(field, ty)| {
                let mut value = |cell| match *field {
                    // The row key has no `NA`, and is sorted.
                    "rid" => Value::Int32(i32::try_from(cell).expect("small")),
                    _ => values::exact_value(choices, ty),
                };
                let field_values = (0..cells).map(&mut value).collect();
                ((*field).into(), ModelField::Values(field_values))
            })
            .collect();
        let fields = fields
            .into_iter()
            .map(|(field, ty)| (field.into(), ty))
            .collect();
        let roles = roles
            .into_iter()
            .map(|(role, dimension, _)| (role.into(), dimension.clone()))
            .collect();
        let values = ModelFrame {
            extents,
            fields: values,
        };
        data.insert(name.into(), values);
        Frame::read(&source, name, roles, fields).expect("the fields have different names")
    };
    let rows_frame = frame(
        "R",
        vec![("row", &row, rows)],
        vec![
            ("rid", HailType::Int32),
            ("AF", HailType::Float64),
            ("gene", HailType::Str),
        ],
    );
    let cols_frame = frame(
        "C",
        vec![("col", &col, cols)],
        vec![
            ("s", HailType::Str),
            ("pop", HailType::Str),
            ("is_case", HailType::Bool),
            ("w", HailType::Float64),
        ],
    );
    let entries = frame(
        "E",
        vec![("row", &row, rows), ("col", &col, cols)],
        vec![
            ("GT", HailType::Call),
            ("DP", HailType::Int32),
            ("y", HailType::Float64),
        ],
    );
    Dataset {
        rows: rows_frame,
        cols: cols_frame,
        entries,
        data,
    }
}

/// A program of up to eight frames over a dataset, which ends in one of them. Expressions do not raise.
pub fn action(choices: &mut Choices, dataset: &Dataset) -> Action {
    let mut frames = vec![
        dataset.entries.clone(),
        dataset.rows.clone(),
        dataset.cols.clone(),
    ];
    for _ in 0..=choices.below(8) {
        let next = if choices.below(3) == 1 {
            made(choices, &frames)
        } else {
            computed(choices, &frames)
        };
        frames.push(next);
    }
    // Mostly the last, which depends on the most.
    let last = frames.len() - 1;
    let chosen = if choices.one_in(4) {
        choices.below(frames.len())
    } else {
        last
    };
    Action::Collect(frames[chosen].clone())
}

const SHAPE: Shape = Shape {
    depth: 2,
    may_raise: false,
};

fn value_fields(input: &str, frame: &Frame) -> Vec<(FieldRef, HailType)> {
    frame
        .fields()
        .filter_map(|(name, ty)| match ty {
            FieldType::Value(ty) => Some((FieldRef::new(input, name), ty.clone())),
            FieldType::Index(_) => None,
        })
        .collect()
}

/// Up to two fields that a frame can be sorted by.
pub(super) fn sort_key(choices: &mut Choices, fields: &[(Name, HailType)]) -> Vec<Name> {
    let sortable = fields.iter().filter(|(_, ty)| ty.is_sortable());
    let mut names: Vec<Name> = sortable.map(|(name, _)| name.clone()).collect();
    let mut key = Vec::new();
    for _ in 0..choices.below(3).min(names.len()) {
        key.push(names.remove(choices.below(names.len())));
    }
    key
}

/// A filter, or less often a sort.
fn made(choices: &mut Choices, frames: &[Frame]) -> Frame {
    let candidates: Vec<&Frame> = frames.iter().filter(|f| f.roles().len() == 1).collect();
    let frame = *recent(choices, &candidates);
    let fields = value_fields(THIS, frame);
    if choices.one_in(4) {
        let fields = fields.into_iter().map(|(field, ty)| (field.field, ty));
        let by = sort_key(choices, &fields.collect::<Vec<_>>());
        let index = format!("up{}", frame.fields().count());
        return frame.sort(&by, &index).expect("fields that can be sorted");
    }
    let keep = exprs::expr(choices, &fields, &HailType::Bool, SHAPE);
    // Compacting a compacted frame needs a second name.
    let index = format!("up{}", frame.fields().count());
    frame.compact(&keep, &index).expect("a well-typed filter")
}

/// The last one half of the time, so that programs build on what they have.
fn recent<'a, T>(choices: &mut Choices, items: &'a [T]) -> &'a T {
    if choices.below(2) == 1 {
        &items[items.len() - 1]
    } else {
        choices.pick(items)
    }
}

/// The inputs and variables of a branch, as they are chosen.
#[derive(Default)]
struct Draft {
    vars: Vec<(Name, Dimension)>,
    inputs: Vec<Input>,
}

impl Draft {
    /// The variable over a dimension. There is one for each.
    fn var(&mut self, dimension: &Dimension) -> Name {
        if let Some((name, _)) = self.vars.iter().find(|(_, other)| other == dimension) {
            return name.clone();
        }
        let name = Name::from(format!("{}{}", dimension.label(), self.vars.len()));
        self.vars.push((name.clone(), dimension.clone()));
        name
    }

    fn input(&mut self, frame: &Frame, at: BTreeMap<Name, Subscript>) -> Name {
        let same = |input: &&Input| input.frame == *frame && input.at == at;
        if let Some(input) = self.inputs.iter().find(same) {
            return input.name.clone();
        }
        let name = Name::from(format!("i{}", self.inputs.len()));
        self.inputs.push(Input {
            name: name.clone(),
            frame: frame.clone(),
            at,
        });
        name
    }

    /// Add a frame, each of whose dimensions is read directly or through an index field.
    fn read(&mut self, choices: &mut Choices, frames: &[Frame], frame: &Frame) {
        let at = frame
            .roles()
            .iter()
            .map(|(role, dimension)| (role.clone(), self.subscript(choices, frames, dimension)))
            .collect();
        self.input(frame, at);
    }

    fn subscript(
        &mut self,
        choices: &mut Choices,
        frames: &[Frame],
        dimension: &Dimension,
    ) -> Subscript {
        let pointing: Vec<(&Frame, &Name)> = frames
            .iter()
            .flat_map(|frame| frame.fields().map(move |(name, ty)| (frame, name, ty)))
            .filter(|(_, _, ty)| matches!(ty, FieldType::Index(index) if index.into == *dimension))
            .map(|(frame, name, _)| (frame, name))
            .collect();
        if pointing.is_empty() || choices.below(3) == 0 {
            return Subscript::Var(self.var(dimension));
        }
        let (frame, field) = *choices.pick(&pointing);
        let at = frame
            .roles()
            .iter()
            .map(|(role, from)| (role.clone(), Subscript::Var(self.var(from))))
            .collect();
        let input = self.input(frame, at);
        Subscript::Through(FieldRef {
            input,
            field: field.clone(),
        })
    }
}

fn computed(choices: &mut Choices, frames: &[Frame]) -> Frame {
    let mut draft = Draft::default();
    let main = recent(choices, frames);
    draft.read(choices, frames, main);
    if choices.below(2) == 1 {
        let other = choices.pick(frames);
        draft.read(choices, frames, other);
    }
    let fields: Vec<_> = draft
        .inputs
        .iter()
        .flat_map(|input| value_fields(&input.name, &input.frame))
        .collect();

    // Two variables over dimensions with one label need different roles.
    let mut to = BTreeMap::new();
    let mut clauses = Vec::new();
    for (name, dimension) in &draft.vars {
        if choices.below(3) == 1 {
            clauses.push((name.clone(), Clause::Reduce));
            continue;
        }
        let role = if to.contains_key(dimension.label()) {
            name.clone()
        } else {
            dimension.label().clone()
        };
        let index = draft.inputs.iter().find_map(|input| {
            let own = input.at.values().eq([&Subscript::Var(name.clone())]);
            let field = input
                .frame
                .fields()
                .find(|(_, ty)| matches!(ty, FieldType::Index(index) if index.one_to_one))
                .map(|(field, _)| field.clone());
            let input = input.name.clone();
            field
                .filter(|_| own)
                .map(|field| Subscript::Through(FieldRef { input, field }))
        });
        let subscript = match index {
            Some(index) if choices.one_in(4) => index,
            _ => Subscript::Var(name.clone()),
        };
        to.insert(role, subscript);
    }

    let mut outputs = Vec::new();
    let mut terms = Vec::new();
    for i in 0..=choices.below(2) {
        let combines = !clauses.is_empty() || choices.one_in(5);
        let numbers = [HailType::Int32, HailType::Float64, HailType::Int64];
        let arg = |choices: &mut Choices, ty: &HailType| exprs::expr(choices, &fields, ty, SHAPE);
        let (aggregator, args) = if !combines {
            let ty = if fields.is_empty() || choices.below(2) == 0 {
                values::hail_type(choices, 0)
            } else {
                choices.pick(&fields).1.clone()
            };
            (None, vec![arg(choices, &ty)])
        } else if choices.below(3) == 0 {
            (Some(Name::from("count")), vec![])
        } else {
            let name = *choices.pick(&["sum", "mean"]);
            let ty = choices.pick(&numbers).clone();
            (Some(Name::from(name)), vec![arg(choices, &ty)])
        };
        let weight = (combines && choices.below(2) == 1).then(|| arg(choices, &HailType::Bool));
        outputs.push((Name::from(format!("x{i}")), aggregator));
        terms.push(Body::Term(Term { args, weight }));
    }
    // An index field of an input, or a variable's own coordinates.
    if clauses.is_empty() && choices.one_in(3) {
        let own = draft
            .vars
            .iter()
            .map(|(name, _)| Subscript::Var(name.clone()));
        let held = draft.inputs.iter().flat_map(|input| {
            let indices = input
                .frame
                .fields()
                .filter(|(_, ty)| matches!(ty, FieldType::Index(_)));
            indices.map(|(field, _)| through(&input.name, field))
        });
        let subscripts: Vec<Subscript> = own.chain(held).collect();
        if !subscripts.is_empty() {
            outputs.push(("at".into(), None));
            terms.push(Body::Index(choices.pick(&subscripts).clone()));
        }
    }
    Frame::index(Statement {
        branches: vec![Branch {
            vars: draft.vars,
            inputs: draft.inputs,
            clauses,
            values: terms,
            to,
        }],
        outputs,
    })
    .expect("a well-typed statement")
}

/// Whether two results are the same, up to the rounding of a sum that was taken in another order.
///
/// # Errors
///
/// If they are not, saying what differs.
pub fn same(expected: &ModelFrame, found: &ModelFrame) -> Result<(), String> {
    let cells: usize = expected.extents.values().product();
    if cells > 0 && expected.extents != found.extents {
        return Err(format!(
            "extents {:?}, and not {:?}",
            found.extents, expected.extents
        ));
    }
    if !expected.fields.keys().eq(found.fields.keys()) {
        return Err(format!("fields {:?}", found.fields.keys()));
    }
    for (name, expected) in &expected.fields {
        let (ModelField::Values(expected), ModelField::Values(found)) =
            (expected, &found.fields[name])
        else {
            return Err(format!("{name} is an index field"));
        };
        let near = |(a, b): (&Value, &Value)| match (a, b) {
            (Value::Float64(a), Value::Float64(b)) => {
                a == b || (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-9 * a.abs().max(1.0)
            }
            _ => a == b,
        };
        if expected.len() != found.len() || !expected.iter().zip(found).all(near) {
            return Err(format!("{name}: {found:?}, and not {expected:?}"));
        }
    }
    Ok(())
}
