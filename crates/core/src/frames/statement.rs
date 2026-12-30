//! The index statement and its typing rules.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::held::Numbers;
use super::{Dimension, FieldType, Frame, FrameError, Header, Held, IndexType};
use crate::aggregators::{self, AggError, WeightType};
use crate::expr::{Env, Expr, FieldRef, TypedExpr, check as check_expr};
use crate::types::{HailType, Name};

/// The one node that computes: for each branch, loop over every combination of its index variables,
/// evaluate a value for each output, and write it into a cell.
///
/// A front end writes one over [`Expr`], and [`Frame::index`] checks it.
#[derive(Clone, Debug)]
pub struct Statement<E = TypedExpr> {
    /// Usually one. All of them write into the same output frame.
    pub branches: Vec<Branch<E>>,
    /// The fields of the output frame, each with the aggregator that combines the values reaching
    /// one cell. `None` is only for an output where no cell can get two values, and a cell that gets
    /// none is then `NA`.
    pub outputs: Vec<(Name, Option<Name>)>,
}

#[derive(Clone, Debug)]
pub struct Branch<E = TypedExpr> {
    /// The index variables, each with the dimension it ranges over.
    pub vars: Vec<(Name, Dimension)>,
    pub inputs: Vec<Input>,
    /// What happens to a variable that the output does not keep.
    pub clauses: Vec<(Name, Clause)>,
    /// One for each output.
    pub values: Vec<Body<E>>,
    /// For each role of the output, the coordinate a value is written to.
    pub to: BTreeMap<Name, Subscript>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clause {
    Reduce,
}

/// A frame read by a branch, with a subscript for each of its roles. The name is local to the
/// branch.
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

/// What a branch gives one output.
#[derive(Clone, Debug)]
pub enum Body<E = TypedExpr> {
    Term(Term<E>),
    /// A coordinate, which makes the output an index field. No aggregator combines coordinates.
    Index(Subscript),
}

/// What a branch sends to one output: the arguments of its aggregator, or one value if it has none.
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

impl<E> Branch<E> {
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

    /// Everything about a branch but its values.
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

/// Check the value a branch sends to one output, and find the output's type, with what it holds if it is a
/// call.
fn check_term(
    branch: &Branch<Expr>,
    env: &Env,
    output: &(Name, Option<Name>),
    term: &Term<Expr>,
) -> Result<(Term, HailType, Numbers), FrameError> {
    let typed = |expr: &Expr| -> Result<TypedExpr, FrameError> {
        if let Some(field) = index_field_read(branch, expr) {
            return Err(FrameError::IndexFieldAsValue(field));
        }
        Ok(check_expr(expr, env)?)
    };
    let args = term.args.iter().map(typed).collect::<Result<Vec<_>, _>>()?;
    let weight = term.weight.as_ref().map(typed).transpose()?;
    check_points(branch, term, args.iter().chain(&weight))?;
    let numbers = |expr: &TypedExpr| Numbers::of(expr, &|field| branch.held(field));
    let each = args.iter().map(numbers);
    let numbers_of_args = each.collect::<Result<Vec<_>, _>>()?;
    weight.as_ref().map(numbers).transpose()?;
    let (output, aggregator) = output;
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
        aggregator.signature().result.clone()
    } else {
        let ([value], None, None) = (args.as_slice(), &weight, &term.measure) else {
            return Err(FrameError::NotOneValue(output.clone()));
        };
        if branch.can_collide()? {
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
            under: branch.kept(output, &into, under)?,
            into,
        }),
        numbers => numbers,
    };
    Ok((term, ty, numbers))
}

/// Whether what is sent for each point of a continuous dimension is the same all along a stretch, and says
/// what a stretch weighs.
fn check_points<'a>(
    branch: &Branch<Expr>,
    term: &Term<Expr>,
    exprs: impl Iterator<Item = &'a TypedExpr>,
) -> Result<(), FrameError> {
    let measured = term.measure.as_ref().map(Measure::var);
    if let Some(var) = measured {
        let over = branch.dimension(&Subscript::Var(var.clone()))?;
        if over.domain().is_none() || !branch.is_combined(var)? {
            return Err(FrameError::NotMeasured(var.clone()));
        }
    }
    for (var, over) in &branch.vars {
        if over.domain().is_some() && measured != Some(var) {
            return Err(FrameError::NeedsMeasure(over.label().clone()));
        }
    }
    for field in exprs.flat_map(TypedExpr::fields_read) {
        let input = branch.input(&field.input)?;
        let is_point = |at: &Subscript| {
            let over = branch.dimension(at);
            matches!(at, Subscript::Var(_)) && over.is_ok_and(|over| over.domain().is_some())
        };
        if input.at.values().any(is_point) && input.frame.key_names().contains(&field.field) {
            return Err(FrameError::DiffersAtEachPoint(field));
        }
    }
    Ok(())
}

fn index_field_read(branch: &Branch<Expr>, expr: &Expr) -> Option<FieldRef> {
    match expr {
        Expr::Field(field) => branch.index_type(field).is_ok().then(|| field.clone()),
        Expr::Literal(..) => None,
        Expr::Apply(_, args) => args.iter().find_map(|arg| index_field_read(branch, arg)),
        Expr::If(condition, then, otherwise) => [condition, then, otherwise]
            .into_iter()
            .find_map(|expr| index_field_read(branch, expr)),
        Expr::Struct(fields) => fields
            .iter()
            .find_map(|(_, value)| index_field_read(branch, value)),
        Expr::GetField(base, _) => index_field_read(branch, base),
    }
}

fn check_index(
    branch: &Branch<Expr>,
    output: &(Name, Option<Name>),
    subscript: &Subscript,
) -> Result<IndexType, FrameError> {
    let (output, aggregator) = output;
    if aggregator.is_some() {
        return Err(FrameError::CoordinatesCombined(output.clone()));
    }
    if branch.can_collide()? {
        return Err(FrameError::NeedsAggregator(output.clone()));
    }
    branch.kept_parents(output, subscript)?;
    branch.holds(subscript)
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
    if let (true, Some((output, _))) = (
        statement.branches.len() > 1,
        statement.outputs.iter().find(|(_, agg)| agg.is_none()),
    ) {
        return Err(FrameError::NeedsAggregator(output.clone()));
    }
    let mut types: Vec<FieldType> = Vec::new();
    let mut numbers = vec![Numbers::None; statement.outputs.len()];
    let mut branches = Vec::new();
    for branch in statement.branches {
        branch.check_indexing()?;
        if branch.values.len() != statement.outputs.len() {
            return Err(FrameError::WrongNumberOfValues);
        }
        let writes = branch.header()?;
        if *header.get_or_insert_with(|| writes.clone()) != writes {
            return Err(FrameError::BranchDimensionsDiffer);
        }

        let env = branch.env()?;
        let mut values = Vec::new();
        for (i, (output, body)) in statement.outputs.iter().zip(&branch.values).enumerate() {
            let (body, ty) = match body {
                Body::Term(term) => {
                    let (term, ty, held) = check_term(&branch, &env, output, term)?;
                    numbers[i] = numbers[i].clone().with(held)?;
                    (Body::Term(term), FieldType::Value(ty))
                }
                Body::Index(subscript) => {
                    let ty = check_index(&branch, output, subscript)?;
                    (Body::Index(subscript.clone()), FieldType::Index(ty))
                }
            };
            values.push(body);
            match (types.get(i), ty) {
                (None, ty) => types.push(ty),
                (Some(FieldType::Value(first)), FieldType::Value(other)) if *first != other => {
                    return Err(FrameError::BranchTypesDiffer {
                        output: output.0.clone(),
                        first: first.clone(),
                        other,
                    });
                }
                _ => {}
            }
        }
        branches.push(Branch {
            vars: branch.vars,
            inputs: branch.inputs,
            clauses: branch.clauses,
            values,
            to: branch.to,
        });
    }
    let header = header.ok_or(FrameError::WrongNumberOfValues)?;

    let statement = Statement {
        branches,
        outputs: statement.outputs,
    };
    let names = statement.outputs.iter().map(|(name, _)| name.clone());
    let fields = names.clone().zip(types).collect();
    let held = names.zip(numbers);
    let held = held.filter_map(|(name, numbers)| Some((name, numbers.held()?)));
    Ok(Checked {
        header,
        fields,
        held: held.collect(),
        statement,
    })
}
