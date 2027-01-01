//! The index statement and its typing rules.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::held::Numbers;
use super::{Dimension, FieldType, Frame, FrameError, Header, Held, IndexType};
use crate::aggregators::{self, AggError, WeightType};
use crate::expr::{Env, Expr, FieldRef, TypedExpr, check as check_expr};
use crate::types::{HailType, Name};

/// The one node that computes: lines that write into the fields of one frame. Each has a loop of its own, so
/// what a line means does not depend on the others.
///
/// A front end writes one over [`Expr`], and [`Frame::index`] checks it.
#[derive(Clone, Debug)]
pub struct Statement<E = TypedExpr> {
    pub outputs: Vec<Output<E>>,
    /// What gives the coordinates of a frame with no field, which has no line. Otherwise there is none.
    pub bare: Option<Loop>,
}

/// A field of the frame that a statement computes.
#[derive(Clone, Debug)]
pub struct Output<E = TypedExpr> {
    pub name: Name,
    /// What combines the values that reach one cell. `None` is only for a field where no cell can get two
    /// values, and a cell that gets none is then `NA`.
    pub aggregator: Option<Name>,
    /// Usually one. The aggregator sees the values of the first line first.
    pub lines: Vec<Line<E>>,
}

/// For every combination of the variables of a loop, evaluate a value and write it into a cell.
#[derive(Clone, Debug)]
pub struct Line<E = TypedExpr> {
    pub over: Loop,
    pub value: Body<E>,
}

/// What a line goes over, what it reads there, and where it writes.
#[derive(Clone, Debug)]
pub struct Loop {
    /// The index variables, each with the dimension it ranges over.
    pub vars: Vec<(Name, Dimension)>,
    pub inputs: Vec<Input>,
    /// What happens to a variable that the output does not keep.
    pub clauses: Vec<(Name, Clause)>,
    /// For each role of the output, the coordinate a value is written to.
    pub to: BTreeMap<Name, Subscript>,
}

impl<E> Statement<E> {
    /// Fields with one line each, over the same loop.
    pub fn over(over: Loop, outputs: Vec<(Name, Option<Name>, Body<E>)>) -> Statement<E> {
        if outputs.is_empty() {
            return Statement {
                outputs: vec![],
                bare: Some(over),
            };
        }
        let outputs = outputs.into_iter().map(|(name, aggregator, value)| {
            let over = over.clone();
            Output {
                name,
                aggregator,
                lines: vec![Line { over, value }],
            }
        });
        Statement {
            outputs: outputs.collect(),
            bare: None,
        }
    }

    pub fn output(&self, name: &Name) -> Option<&Output<E>> {
        self.outputs.iter().find(|output| output.name == *name)
    }

    /// Every loop, those of the first field first.
    pub fn loops(&self) -> impl Iterator<Item = &Loop> {
        let lines = self.outputs.iter().flat_map(|output| &output.lines);
        lines.map(|line| &line.over).chain(&self.bare)
    }
}

impl<E> Output<E> {
    /// Its line, if it has one.
    pub fn only_line(&self) -> Option<&Line<E>> {
        match &self.lines[..] {
            [line] => Some(line),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clause {
    Reduce,
}

/// A frame read in a loop, with a subscript for each of its roles. The name is local to the loop.
#[derive(Clone, Debug)]
pub struct Input {
    pub name: Name,
    pub frame: Frame,
    pub at: BTreeMap<Name, Subscript>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subscript {
    Var(Name),
    /// An index field of one of the inputs, at that input's own subscripts.
    Through(FieldRef),
}

/// What a line gives its field.
#[derive(Clone, Debug)]
pub enum Body<E = TypedExpr> {
    Term(Term<E>),
    /// A coordinate, which makes the output an index field. No aggregator combines coordinates.
    Index(Subscript),
}

/// What a line sends to its field: the arguments of the aggregator, or one value if it has none.
#[derive(Clone, Debug)]
pub struct Term<E = TypedExpr> {
    pub args: Vec<E>,
    pub weight: Option<E>,
    /// It scales the weight. A variable over the points of a continuous dimension is reduced by one, since
    /// nothing lists them.
    pub measure: Option<Measure>,
}

/// What a stretch of a continuous dimension weighs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Measure {
    /// `bp(p)`: the number of base pairs, which are the points themselves.
    BasePairs(Name),
}

impl Measure {
    /// The variable that it measures.
    pub fn var(&self) -> &Name {
        let Measure::BasePairs(var) = self;
        var
    }

    /// The same measure of another variable.
    #[must_use]
    pub fn of(&self, var: &Name) -> Measure {
        let Measure::BasePairs(_) = self;
        Measure::BasePairs(var.clone())
    }

    pub fn weight_type(&self) -> WeightType {
        let Measure::BasePairs(_) = self;
        WeightType::Natural
    }
}

impl<E> Term<E> {
    /// What an aggregator with these arguments gets, with no weight.
    pub fn of(args: Vec<E>) -> Term<E> {
        Term {
            args,
            weight: None,
            measure: None,
        }
    }

    pub fn value(value: E) -> Term<E> {
        Term::of(vec![value])
    }
}

impl Body {
    /// Every field the body reads, or the index field it goes through first.
    pub fn fields_read(&self) -> BTreeSet<FieldRef> {
        match self {
            Body::Term(term) => {
                let exprs = term.args.iter().chain(&term.weight);
                exprs.flat_map(TypedExpr::fields_read).collect()
            }
            Body::Index(Subscript::Through(field)) => [field.clone()].into(),
            Body::Index(Subscript::Var(_)) => BTreeSet::new(),
        }
    }
}

impl fmt::Display for Subscript {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Subscript::Var(name) => write!(f, "{name}"),
            Subscript::Through(field) => write!(f, "{field}"),
        }
    }
}

impl Loop {
    pub(crate) fn input(&self, name: &Name) -> Result<&Input, FrameError> {
        self.inputs
            .iter()
            .find(|input| input.name == *name)
            .ok_or_else(|| FrameError::UnknownInput(name.clone()))
    }

    fn index_type(&self, field: &FieldRef) -> Result<&IndexType, FrameError> {
        match self.input(&field.input)?.frame.field(&field.field) {
            Some(FieldType::Index(index)) => Ok(index),
            _ => Err(FrameError::NotAnIndexField(field.clone())),
        }
    }

    pub fn is_reduced(&self, var: &Name) -> bool {
        self.clauses.iter().any(|(reduced, _)| reduced == var)
    }

    /// The dimension a subscript gives a coordinate of.
    pub(crate) fn dimension(&self, subscript: &Subscript) -> Result<&Dimension, FrameError> {
        match subscript {
            Subscript::Var(name) => self
                .vars
                .iter()
                .find(|(var, _)| var == name)
                .map(|(_, dimension)| dimension)
                .ok_or_else(|| FrameError::UnknownVariable(name.clone())),
            Subscript::Through(field) => Ok(&self.index_type(field)?.into),
        }
    }

    /// The variables a subscript depends on. `under` lists the inputs being subscripted, outermost
    /// first.
    fn varies(
        &self,
        subscript: &Subscript,
        under: &mut Vec<Name>,
    ) -> Result<BTreeSet<Name>, FrameError> {
        match subscript {
            Subscript::Var(name) => Ok([name.clone()].into()),
            Subscript::Through(field) => self.input_varies(&field.input, under),
        }
    }

    /// The variables that the fields of an input vary along.
    fn input_varies(
        &self,
        name: &Name,
        under: &mut Vec<Name>,
    ) -> Result<BTreeSet<Name>, FrameError> {
        if under.contains(name) {
            return Err(FrameError::CircularSubscript(name.clone()));
        }
        under.push(name.clone());
        let mut varies = BTreeSet::new();
        for subscript in self.input(name)?.at.values() {
            varies.extend(self.varies(subscript, under)?);
        }
        under.pop();
        Ok(varies)
    }

    fn check_role(
        &self,
        role: &Name,
        expected: &Dimension,
        subscript: &Subscript,
    ) -> Result<(), FrameError> {
        let found = self.dimension(subscript)?;
        if found == expected {
            return Ok(());
        }
        Err(FrameError::WrongDimension {
            subscript: subscript.to_string(),
            role: role.clone(),
            expected: expected.label().clone(),
            found: found.label().clone(),
        })
    }

    /// Everything about a line but its value.
    fn check_indexing(&self) -> Result<(), FrameError> {
        distinct(self.vars.iter().map(|(name, _)| name))?;
        distinct(self.inputs.iter().map(|input| &input.name))?;
        distinct(self.clauses.iter().map(|(name, _)| name))?;
        for input in &self.inputs {
            for role in input.at.keys() {
                if !input.frame.roles().contains_key(role) {
                    return Err(FrameError::UnknownRole {
                        input: input.name.clone(),
                        role: role.clone(),
                    });
                }
            }
            for (role, dimension) in input.frame.roles() {
                let subscript = input
                    .at
                    .get(role)
                    .ok_or_else(|| FrameError::MissingSubscript {
                        input: input.name.clone(),
                        role: role.clone(),
                    })?;
                self.check_role(role, dimension, subscript)?;
            }
            self.input_varies(&input.name, &mut vec![])?;
        }
        self.check_parents()?;
        for (var, _) in &self.clauses {
            self.dimension(&Subscript::Var(var.clone()))?;
        }
        let mut written = BTreeSet::new();
        for subscript in self.to.values() {
            self.dimension(subscript)?;
            written.extend(self.varies(subscript, &mut vec![])?);
        }
        for (var, over) in &self.vars {
            // What is kept has a value for each point, and what is reduced says what they weigh.
            if over.domain().is_some() && !self.is_combined(var)? {
                return Err(FrameError::AtEachPoint(over.label().clone()));
            }
            let read = self.inputs.iter().any(|input| {
                input
                    .at
                    .values()
                    .any(|at| *at == Subscript::Var(var.clone()))
            });
            if !read {
                return Err(FrameError::VariableNotRead(var.clone()));
            }
            match (self.is_reduced(var), written.contains(var)) {
                (true, true) => return Err(FrameError::ReducedVariableWritten(var.clone())),
                (false, false) => return Err(FrameError::VariableNotWritten(var.clone())),
                _ => {}
            }
        }
        Ok(())
    }

    /// The variables that a coordinate tells apart: no two of their values lead to the same one. That of a
    /// ragged dimension is taken with its parents.
    fn told_apart(&self, subscript: &Subscript) -> Result<BTreeSet<Name>, FrameError> {
        let mut told_apart = BTreeSet::new();
        match subscript {
            Subscript::Var(var) => {
                told_apart.insert(var.clone());
            }
            Subscript::Through(field) if self.index_type(field)?.one_to_one => {
                for at in self.input(&field.input)?.at.values() {
                    told_apart.extend(self.told_apart(at)?);
                }
            }
            Subscript::Through(_) => {}
        }
        Ok(told_apart)
    }

    /// Whether a variable is reduced, or only says which group a value goes to.
    fn is_combined(&self, var: &Name) -> Result<bool, FrameError> {
        for subscript in self.to.values() {
            if self.told_apart(subscript)?.contains(var) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether two combinations of the variables can write to one cell.
    fn can_collide(&self) -> Result<bool, FrameError> {
        let mut told_apart = BTreeSet::new();
        for subscript in self.to.values() {
            told_apart.extend(self.told_apart(subscript)?);
        }
        Ok(self.vars.iter().any(|(var, _)| !told_apart.contains(var)))
    }

    /// Whether each value is written where it was computed. One written through an index field is not, even if
    /// its values are known to be alone there: the keys that rows are grouped by may be unique.
    pub(super) fn is_each(&self) -> bool {
        let mut to = self.to.values();
        self.clauses.is_empty() && to.all(|at| matches!(at, Subscript::Var(_)))
    }

    /// Whether a subscript is a coordinate for every combination of the variables.
    fn never_na(&self, subscript: &Subscript) -> Result<bool, FrameError> {
        let Subscript::Through(field) = subscript else {
            return Ok(true);
        };
        let mut never = self.index_type(field)?.never_na;
        for at in self.input(&field.input)?.at.values() {
            never &= self.never_na(at)?;
        }
        Ok(never)
    }

    /// Whether every cell of the output is written, because it is over some of the variables.
    fn writes_every_cell(&self) -> bool {
        let to: Vec<&Subscript> = self.to.values().collect();
        let own = |(i, at): (usize, &&Subscript)| {
            matches!(at, Subscript::Var(_)) && !to[..i].contains(at)
        };
        to.iter().enumerate().all(own)
    }

    /// The type of an output that holds this subscript's coordinates.
    fn holds(&self, subscript: &Subscript) -> Result<IndexType, FrameError> {
        let into = self.dimension(subscript)?.clone();
        let mut fields = Vec::new();
        let mut at = subscript;
        // Each index field on the way, as long as one is read at a single subscript.
        while let Subscript::Through(field) = at {
            fields.push(self.index_type(field)?);
            let mut subscripts = self.input(&field.input)?.at.values();
            match (subscripts.next(), subscripts.next()) {
                (Some(only), None) => at = only,
                _ => break,
            }
        }
        // Otherwise the output repeats coordinates, or has cells that nothing is written to.
        let one_path =
            matches!(at, Subscript::Var(_)) && self.vars.len() == 1 && self.to.values().eq([at]);
        let every = |fact: fn(&IndexType) -> bool| one_path && fields.iter().all(|ty| fact(ty));
        Ok(IndexType {
            into,
            one_to_one: every(|ty| ty.one_to_one),
            onto: every(|ty| ty.onto),
            keeps_order: every(|ty| ty.keeps_order),
            never_na: self.writes_every_cell() && self.never_na(subscript)?,
        })
    }

    fn env(&self) -> Result<Env, FrameError> {
        let mut env = Env::default();
        for input in &self.inputs {
            let varies = self.input_varies(&input.name, &mut vec![])?;
            for (field, ty) in input.frame.fields() {
                if let FieldType::Value(ty) = ty {
                    let field = FieldRef {
                        input: input.name.clone(),
                        field: field.clone(),
                    };
                    env.bind(field, ty.clone(), varies.clone());
                }
            }
        }
        Ok(env)
    }
}

fn distinct<'a>(names: impl Iterator<Item = &'a Name>) -> Result<(), FrameError> {
    let mut seen = BTreeSet::new();
    for name in names {
        if !seen.insert(name) {
            return Err(FrameError::RepeatedName(name.clone()));
        }
    }
    Ok(())
}

/// The kind of weight an expression of this type is.
pub(crate) fn weight_type(ty: &HailType) -> Option<WeightType> {
    match ty {
        HailType::Bool => Some(WeightType::Bool),
        HailType::Int64 => Some(WeightType::Integer),
        HailType::Float64 => Some(WeightType::Real),
        _ => None,
    }
}

/// Check the value that a line sends to its field, and find the field's type, with what it holds if it is a
/// call.
fn check_term(
    over: &Loop,
    env: &Env,
    output: &Output<Expr>,
    term: &Term<Expr>,
) -> Result<(Term, HailType, Numbers), FrameError> {
    let typed = |expr: &Expr| -> Result<TypedExpr, FrameError> {
        if let Some(field) = index_field_read(over, expr) {
            return Err(FrameError::IndexFieldAsValue(field));
        }
        Ok(check_expr(expr, env)?)
    };
    let args = term.args.iter().map(typed).collect::<Result<Vec<_>, _>>()?;
    let weight = term.weight.as_ref().map(typed).transpose()?;
    check_points(over, term, args.iter().chain(&weight))?;
    let numbers = |expr: &TypedExpr| Numbers::of(expr, &|field| over.held(field));
    let each = args.iter().map(numbers);
    let numbers_of_args = each.collect::<Result<Vec<_>, _>>()?;
    weight.as_ref().map(numbers).transpose()?;
    let is_only = output.lines.len() == 1;
    let Output {
        name: output,
        aggregator,
        ..
    } = output;
    let ty = if let Some(name) = aggregator {
        let types: Vec<HailType> = args.iter().map(|arg| arg.ty().clone()).collect();
        let aggregator =
            aggregators::resolve(name, &types).ok_or_else(|| FrameError::NoSuchAggregator {
                name: name.clone(),
                types,
            })?;
        if let Some(weight) = &weight {
            let ty = weight_type(weight.ty())
                .ok_or_else(|| FrameError::BadWeight(weight.ty().clone()))?;
            if !aggregator.properties().scalars.accepts(ty) {
                return Err(AggError::WeightNotAccepted(ty.arrow()).into());
            }
            if term.measure.is_some() && ty != WeightType::Bool {
                return Err(FrameError::TwoWeights(output.clone()));
            }
        }
        if let Some(measure) = &term.measure {
            let ty = measure.weight_type();
            if !aggregator.properties().scalars.accepts(ty) {
                return Err(AggError::WeightNotAccepted(ty.arrow()).into());
            }
        }
        if args.is_empty() && is_only && over.is_each() {
            return Err(FrameError::CountsOne(output.clone()));
        }
        aggregator.signature().result.clone()
    } else {
        let ([value], None, None) = (args.as_slice(), &weight, &term.measure) else {
            return Err(FrameError::NotOneValue(output.clone()));
        };
        if over.can_collide()? {
            return Err(FrameError::NeedsAggregator(output.clone()));
        }
        value.ty().clone()
    };
    let measure = term.measure.clone();
    let term = Term {
        args,
        weight,
        measure,
    };
    // What gives a call gives one that it got.
    let numbers = match ty {
        HailType::Call => numbers_of_args.into_iter().next(),
        _ => None,
    };
    let numbers = match numbers.unwrap_or(Numbers::None) {
        Numbers::Of(Held { into, under }) => Numbers::Of(Held {
            under: over.kept(output, &into, under)?,
            into,
        }),
        numbers => numbers,
    };
    Ok((term, ty, numbers))
}

/// Whether what is sent for each point of a continuous dimension is the same all along a stretch, and says
/// what a stretch weighs.
fn check_points<'a>(
    over: &Loop,
    term: &Term<Expr>,
    exprs: impl Iterator<Item = &'a TypedExpr>,
) -> Result<(), FrameError> {
    let measured = term.measure.as_ref().map(Measure::var);
    if let Some(var) = measured {
        let dimension = over.dimension(&Subscript::Var(var.clone()))?;
        if dimension.domain().is_none() || !over.is_combined(var)? {
            return Err(FrameError::NotMeasured(var.clone()));
        }
    }
    for (var, dimension) in &over.vars {
        if dimension.domain().is_some() && measured != Some(var) {
            return Err(FrameError::NeedsMeasure(dimension.label().clone()));
        }
    }
    for field in exprs.flat_map(TypedExpr::fields_read) {
        let input = over.input(&field.input)?;
        let is_point = |at: &Subscript| {
            let dimension = over.dimension(at);
            matches!(at, Subscript::Var(_)) && dimension.is_ok_and(|at| at.domain().is_some())
        };
        if input.at.values().any(is_point) && input.frame.key_names().contains(&field.field) {
            return Err(FrameError::DiffersAtEachPoint(field));
        }
    }
    Ok(())
}

fn index_field_read(over: &Loop, expr: &Expr) -> Option<FieldRef> {
    match expr {
        Expr::Field(field) => over.index_type(field).is_ok().then(|| field.clone()),
        Expr::Literal(..) => None,
        Expr::Apply(_, args) => args.iter().find_map(|arg| index_field_read(over, arg)),
        Expr::If(condition, then, otherwise) => [condition, then, otherwise]
            .into_iter()
            .find_map(|expr| index_field_read(over, expr)),
        Expr::Struct(fields) => fields
            .iter()
            .find_map(|(_, value)| index_field_read(over, value)),
        Expr::GetField(base, _) => index_field_read(over, base),
    }
}

fn check_index(
    over: &Loop,
    output: &Output<Expr>,
    subscript: &Subscript,
) -> Result<IndexType, FrameError> {
    let Output {
        name: output,
        aggregator,
        ..
    } = output;
    if aggregator.is_some() {
        return Err(FrameError::CoordinatesCombined(output.clone()));
    }
    if over.can_collide()? {
        return Err(FrameError::NeedsAggregator(output.clone()));
    }
    over.kept_parents(output, subscript)?;
    over.holds(subscript)
}

/// A statement, and what the frame that it computes is.
pub(super) struct Checked {
    pub header: Header,
    pub fields: Vec<(Name, FieldType)>,
    pub held: BTreeMap<Name, Held>,
    pub statement: Statement,
}

pub(super) fn check(statement: Statement<Expr>) -> Result<Checked, FrameError> {
    let mut header: Option<Header> = None;
    // Whatever the lines write to, they make one frame.
    let mut writes_to = |over: &Loop| {
        over.check_indexing()?;
        let writes = over.header()?;
        match *header.get_or_insert_with(|| writes.clone()) == writes {
            true => Ok(()),
            false => Err(FrameError::LineDimensionsDiffer),
        }
    };
    if statement.bare.is_some() != statement.outputs.is_empty() {
        return Err(FrameError::NoLine);
    }
    statement.bare.iter().try_for_each(&mut writes_to)?;
    let mut fields = Vec::new();
    let mut held = BTreeMap::new();
    let mut outputs = Vec::new();
    for output in statement.outputs {
        if output.lines.len() > 1 && output.aggregator.is_none() {
            return Err(FrameError::NeedsAggregator(output.name));
        }
        let mut lines = Vec::new();
        let mut known: Option<FieldType> = None;
        // The aggregator is one function, so every line sends it the same types.
        let mut sent: Option<Vec<HailType>> = None;
        let mut numbers = Numbers::None;
        for Line { over, value } in &output.lines {
            writes_to(over)?;
            let (value, ty) = match value {
                Body::Term(term) => {
                    let (term, ty, held) = check_term(over, &over.env()?, &output, term)?;
                    numbers = numbers.with(held)?;
                    let types: Vec<_> = term.args.iter().map(|arg| arg.ty().clone()).collect();
                    let first = sent.get_or_insert_with(|| types.clone());
                    if *first != types {
                        return Err(FrameError::LineTypesDiffer {
                            output: output.name.clone(),
                            first: first.clone(),
                            other: types,
                        });
                    }
                    (Body::Term(term), FieldType::Value(ty))
                }
                Body::Index(subscript) => {
                    let ty = check_index(over, &output, subscript)?;
                    (Body::Index(subscript.clone()), FieldType::Index(ty))
                }
            };
            known.get_or_insert(ty);
            let over = over.clone();
            lines.push(Line { over, value });
        }
        fields.push((output.name.clone(), known.ok_or(FrameError::NoLine)?));
        if let Some(numbers) = numbers.held() {
            held.insert(output.name.clone(), numbers);
        }
        outputs.push(Output {
            name: output.name,
            aggregator: output.aggregator,
            lines,
        });
    }
    Ok(Checked {
        header: header.ok_or(FrameError::NoLine)?,
        fields,
        held,
        statement: Statement {
            outputs,
            bare: statement.bare,
        },
    })
}
