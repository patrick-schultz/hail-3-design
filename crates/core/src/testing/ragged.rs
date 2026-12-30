//! Generated programs that have ragged dimensions: the elements of arrays and calls, and stored ones.

use std::collections::BTreeMap;

use crate::expr::{Expr, FieldRef};
use crate::frames::{
    Action, Body, Branch, Clause, Dimension, FieldType, Frame, FrameError, FrameKind, Held, Input,
    Parents, Statement, Subscript, Term,
};
use crate::types::{HailType, Name, Value};

use super::frames::{Dataset, SHAPE, grouped, made, recent, term, value_fields};
use super::{Choices, exprs};

/// A program of up to eight frames over a dataset [with ragged frames](Dataset::with_ragged), which ends in one
/// of them. Expressions do not raise.
pub fn action(choices: &mut Choices, dataset: &Dataset) -> Action {
    let mut frames = vec![
        dataset.entries.clone(),
        dataset.rows.clone(),
        dataset.cols.clone(),
    ];
    frames.extend(dataset.ragged.iter().cloned());
    for _ in 0..=choices.below(8) {
        match choices.below(10) {
            0 | 1 => frames.extend(elements(choices, &frames)),
            2 => frames.push(made(choices, &frames)),
            3 => frames.extend(grouped(choices, &frames)),
            4 | 5 => frames.extend(copies(choices, &frames)),
            _ => frames.push(computed(choices, &frames)),
        }
    }
    Action::Collect(frames.pop().expect("it has the stored ones"))
}

/// A frame with an array computed from the fields of another, and the elements of it.
fn elements(choices: &mut Choices, frames: &[Frame]) -> Vec<Frame> {
    let frame = recent(choices, frames);
    let element = choices.pick(&[HailType::Int32, HailType::Float64]).clone();
    let list = HailType::array(element);
    let mut draft = Draft::default();
    let to = draft.everywhere(frame);
    draft.input(frame, to.clone());
    let list = exprs::expr(choices, &draft.fields(), &list, SHAPE);
    let outputs = vec![("list".into(), None)];
    let lists = draft.statement(vec![], vec![term([list])], to, outputs);
    let lists = lists.expect("a well-typed statement");
    let mut labels = ["elem", "of", "ord"].into_iter();
    let label = labels.find(|label| !frame.roles().contains_key(*label));
    let made = label.map(|label| lists.elements("list", label).expect("an array"));
    [lists].into_iter().chain(made).collect()
}

/// The elements of the calls of some frame that hold coordinates, or the calls that do not, looked up.
fn copies(choices: &mut Choices, frames: &[Frame]) -> Option<Frame> {
    let calls = frames.iter().flat_map(|frame| {
        let fields = frame.fields().map(|(name, _)| name);
        let held = fields.filter(|name| frame.held(name).is_some());
        held.map(move |name| (frame, name))
    });
    let calls: Vec<(&Frame, &Name)> = calls.collect();
    let (frame, name) = *choices.pick(&calls);
    let stored = &calls[0].0;
    if choices.one_in(3) {
        let FrameKind::Read { calls, .. } = stored.kind() else {
            unreachable!("the first is stored")
        };
        let looked_up = stored.lookup_number(&"num".into(), &calls[0].1, "to");
        return Some(looked_up.expect("the alleles of the same rows"));
    }
    let mut labels = ["copy", "of", "onto"].into_iter();
    let label = labels.find(|label| !frame.roles().contains_key(*label))?;
    Some(frame.elements(name, label).expect("a call"))
}

/// The inputs and variables of a branch, as they are chosen.
#[derive(Clone, Default)]
struct Draft {
    vars: Vec<(Name, Dimension)>,
    inputs: Vec<Input>,
}

impl Draft {
    /// The branch so far, for what it says of a subscript.
    fn branch(&self) -> Branch<Expr> {
        Branch {
            vars: self.vars.clone(),
            inputs: self.inputs.clone(),
            clauses: vec![],
            values: vec![],
            to: BTreeMap::new(),
        }
    }

    fn fields(&self) -> Vec<(FieldRef, HailType)> {
        let inputs = self.inputs.iter();
        inputs
            .flat_map(|input| value_fields(&input.name, &input.frame))
            .collect()
    }

    /// Calls that hold the same coordinates, if some input has one.
    fn calls(&self, choices: &mut Choices) -> Option<(Held, Vec<FieldRef>)> {
        let branch = self.branch();
        let fields = self.inputs.iter().flat_map(|input| {
            let fields = input.frame.fields();
            fields.map(|(field, _)| FieldRef::new(&input.name, field))
        });
        let calls = fields.filter_map(|field| Some((branch.held(&field)?, field)));
        let mut calls: Vec<(Held, FieldRef)> = calls.collect();
        if calls.is_empty() {
            return None;
        }
        let held = choices.pick(&calls).0.clone();
        calls.retain(|(other, _)| *other == held);
        Some((held, calls.into_iter().map(|(_, field)| field).collect()))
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

    /// New variables for a frame, one for each of its roles.
    fn everywhere(&mut self, frame: &Frame) -> BTreeMap<Name, Subscript> {
        let roles = frame.header().in_order().into_iter();
        let at = roles.map(|role| {
            let name = Name::from(format!("v{}", self.vars.len()));
            self.vars.push((name.clone(), frame.roles()[role].clone()));
            (role.clone(), Subscript::Var(name))
        });
        at.collect()
    }

    /// Read a frame at variables that there are, or at index fields, or else at new variables.
    fn read(
        &mut self,
        choices: &mut Choices,
        frames: &[Frame],
        frame: &Frame,
        depth: usize,
    ) -> Name {
        let mut at: BTreeMap<Name, Subscript> = BTreeMap::new();
        for role in frame.header().in_order() {
            let over = &frame.roles()[role];
            let under = self.under(frame, role, &at);
            let subscript = self.subscript(choices, frames, over, &under, depth);
            at.insert(role.clone(), subscript);
        }
        self.input(frame, at)
    }

    /// Where the parents of a role are, with the frame at these subscripts so far.
    fn under(&self, frame: &Frame, role: &Name, at: &BTreeMap<Name, Subscript>) -> Parents {
        let Some(parents) = frame.header().under.get(role) else {
            return Parents::new();
        };
        let branch = self.branch();
        let place = |role: &Name| crate::frames::Place::of(&branch, &at[role]);
        let parents = parents.iter();
        parents
            .map(|(name, parent)| (name.clone(), parent.substitute(&place).source()))
            .collect()
    }

    fn subscript(
        &mut self,
        choices: &mut Choices,
        frames: &[Frame],
        over: &Dimension,
        under: &Parents,
        depth: usize,
    ) -> Subscript {
        let points = |ty: &FieldType| matches!(ty, FieldType::Index(ty) if ty.into == *over);
        let pointing = frames.iter().flat_map(|frame| {
            let fields = frame.fields().filter(|(_, ty)| points(ty));
            fields.map(move |(name, _)| (frame, name))
        });
        let pointing: Vec<(&Frame, &Name)> = pointing.collect();
        if depth > 0 && !pointing.is_empty() && choices.below(3) > 0 {
            let (frame, field) = *choices.pick(&pointing);
            let mut tried = self.clone();
            let input = tried.read(choices, frames, frame, depth - 1);
            let subscript = Subscript::Through(FieldRef::new(&input, field));
            // It can point under another parent.
            if tried.branch().parents(&subscript) == *under {
                *self = tried;
                return subscript;
            }
        }
        let branch = self.branch();
        let mut vars = self.vars.iter();
        let same = vars.find(|(name, other)| {
            other == over && branch.parents(&Subscript::Var(name.clone())) == *under
        });
        if let Some((name, _)) = same {
            return Subscript::Var(name.clone());
        }
        let name = Name::from(format!("v{}", self.vars.len()));
        self.vars.push((name.clone(), over.clone()));
        Subscript::Var(name)
    }

    fn statement(
        self,
        clauses: Vec<(Name, Clause)>,
        values: Vec<Body<Expr>>,
        to: BTreeMap<Name, Subscript>,
        outputs: Vec<(Name, Option<Name>)>,
    ) -> Result<Frame, FrameError> {
        let branch = Branch {
            clauses,
            values,
            to,
            ..self.branch()
        };
        Frame::index(Statement {
            branches: vec![branch],
            outputs,
        })
    }
}

fn literal(value: i32) -> Expr {
    Expr::Literal(HailType::Int32, Value::Int32(value))
}

fn computed(choices: &mut Choices, frames: &[Frame]) -> Frame {
    let mut draft = Draft::default();
    let main = recent(choices, frames);
    draft.read(choices, frames, main, 2);
    if choices.below(2) == 1 {
        let other = choices.pick(frames);
        draft.read(choices, frames, other, 1);
    }
    let fields = draft.fields();
    let branch = draft.branch();

    let mut to: BTreeMap<Name, Subscript> = BTreeMap::new();
    let mut clauses = Vec::new();
    let mut goes_through = false;
    let reduces = choices.below(5) < 2;
    for (var, over) in &draft.vars {
        let own = Subscript::Var(var.clone());
        let parents = branch.parents(&own);
        let mut above = parents.values().flat_map(|place| place.vars());
        // What is under a reduced variable is reduced too.
        if reduces && choices.below(2) == 1
            || above.any(|var| clauses.iter().any(|(other, _)| other == var))
        {
            clauses.push((var.clone(), Clause::Reduce));
            continue;
        }
        let inputs = draft.inputs.iter();
        let alone = inputs.filter(|input| input.at.values().eq([&own]));
        let pointing = alone.flat_map(|input| {
            let fields = input.frame.fields();
            let fields = fields.filter(|(_, ty)| matches!(ty, FieldType::Index(_)));
            fields.map(|(field, _)| FieldRef::new(&input.name, field))
        });
        let pointing: Vec<FieldRef> = pointing.collect();
        let role = |over: &Dimension| match to.contains_key(over.label()) {
            true => var.clone(),
            false => over.label().clone(),
        };
        if !pointing.is_empty() && choices.one_in(4) {
            goes_through = true;
            let at = Subscript::Through(choices.pick(&pointing).clone());
            let role = role(branch.dimension(&at).expect("an index field"));
            to.insert(role, at);
        } else {
            to.insert(role(over), own);
        }
    }

    let combines = !clauses.is_empty() || goes_through || choices.one_in(5);
    let numbers = [HailType::Int32, HailType::Float64, HailType::Int64];
    let mut outputs: Vec<(Name, Option<Name>)> = Vec::new();
    let mut values = Vec::new();
    for i in 0..=choices.below(2) {
        let ty = choices.pick(&numbers).clone();
        let value = exprs::expr(choices, &fields, &ty, SHAPE);
        let is_weighted = combines && choices.below(2) == 1;
        let weight = is_weighted.then(|| exprs::expr(choices, &fields, &HailType::Bool, SHAPE));
        outputs.push((format!("x{i}").into(), combines.then(|| "sum".into())));
        values.push(Body::Term(Term {
            weight,
            ..Term::of(vec![value])
        }));
    }
    if !combines && choices.below(3) > 0 {
        let own = draft
            .vars
            .iter()
            .map(|(var, _)| Subscript::Var(var.clone()));
        let held = draft.inputs.iter().flat_map(|input| {
            let fields = input.frame.fields();
            let fields = fields.filter(|(_, ty)| matches!(ty, FieldType::Index(_)));
            fields.map(|(field, _)| Subscript::Through(FieldRef::new(&input.name, field)))
        });
        let mut subscripts: Vec<Subscript> = own.chain(held).collect();
        let is_ragged = |at: &Subscript| branch.dimension(at).is_ok_and(Dimension::is_ragged);
        if choices.below(3) > 0 && subscripts.iter().any(is_ragged) {
            subscripts.retain(is_ragged);
        }
        if !subscripts.is_empty() {
            outputs.push(("at".into(), None));
            values.push(Body::Index(choices.pick(&subscripts).clone()));
        }
    }
    if let Some((held, calls)) = draft.calls(choices) {
        let mut call = || Expr::Field(choices.pick(&calls).clone());
        let (one, other) = (call(), call());
        let is_same = Expr::apply("==", [one.clone(), other.clone()]);
        let count = match choices.below(3) {
            0 => Expr::if_else(is_same, literal(1), literal(0)),
            _ => Expr::apply("n_alt_alleles", [one.clone()]),
        };
        outputs.push(("n".into(), combines.then(|| "sum".into())));
        values.push(term([count]));
        let mut parents = held.under.values().flat_map(|place| place.vars());
        let is_kept = !parents.any(|var| clauses.iter().any(|(other, _)| other == var));
        if is_kept && choices.below(3) > 0 {
            let call = match choices.below(3) {
                0 => {
                    let ty = HailType::Bool;
                    let condition = exprs::expr(choices, &fields, &ty, SHAPE);
                    let none = Expr::Literal(HailType::Call, Value::NA);
                    Expr::if_else(condition, one, if choices.one_in(3) { none } else { other })
                }
                1 => Expr::apply("coalesce", [one, other]),
                _ => one,
            };
            outputs.push(("call".into(), combines.then(|| "first".into())));
            values.push(term([call]));
        }
    }
    let written = draft.clone();
    let made = written.statement(clauses.clone(), values.clone(), to, outputs.clone());
    match made {
        Ok(frame) => frame,
        // What was chosen to write to does not have the parents of something else that is kept.
        Err(FrameError::ParentNotKept { .. }) => {
            let vars = draft.vars.iter().map(|(var, _)| var);
            let kept = vars.filter(|var| !clauses.iter().any(|(other, _)| other == *var));
            let to = kept.map(|var| (var.clone(), Subscript::Var(var.clone())));
            let to = to.collect();
            let is_call = |(name, _): &(Name, Option<Name>)| **name == *"call";
            if outputs.last().is_some_and(is_call) {
                outputs.pop();
                values.pop();
            }
            let made = draft.statement(clauses, values, to, outputs);
            made.expect("a well-typed statement")
        }
        Err(error) => panic!("{error}"),
    }
}
