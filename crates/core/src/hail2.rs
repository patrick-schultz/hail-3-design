//! The Hail 2 layer: tables and matrix tables as Hail 2 defines them, each method emitting
//! unscheduled frames.
//!
//! A method that filters emits a Compact, and a gather of the entries through its index field.
//! `restrict` moves both to where they belong, so nothing here tries to emit few frames.
//!
//! Not built yet: globals; filtered entries; most methods; the methods of [`Table`]; aggregations
//! inside aggregations; conversions to `float32`.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::expr::{self, Env, FieldRef, TypeError};
use crate::frames::{
    Action, Body, Branch, Clause, Dimension, DimensionKind, FieldType, Frame, FrameError, Input,
    Key, Statement, Subscript, THIS, Term,
};
use crate::types::{HailType, Name, Value};
use crate::{aggregators, functions};

/// A Hail 2 expression: one that can have aggregations in it, and is well typed.
///
/// A field remembers the frame it is a field of, so an expression means the same whatever is done
/// to the matrix table it was made from. A method accepts it if that frame is still one of its own.
#[derive(Clone, Debug)]
pub struct Expr(Arc<Node>);

#[derive(Debug)]
struct Node {
    kind: Kind,
    ty: HailType,
}

#[derive(Debug)]
enum Kind {
    Field(Frame, Name),
    Aggregation(Aggregation<Expr>),
    /// An expression over others, which it reads as [`part`] says.
    Of(expr::Expr, Vec<Expr>),
}

/// An aggregator with its arguments, over the elements where `filter` is true.
#[derive(Clone, Debug, PartialEq)]
pub struct Aggregation<E> {
    pub aggregator: Name,
    pub args: Vec<E>,
    pub filter: Option<E>,
}

/// What the expression given to [`Expr::of`] calls the part `i`.
pub fn part(i: usize) -> FieldRef {
    FieldRef::new("part", &i.to_string())
}

const AGGREGATED: &str = "agg";

/// What a statement calls the result of aggregation `i`.
fn result(i: usize) -> FieldRef {
    FieldRef::new(AGGREGATED, &format!("a{i}"))
}

impl Expr {
    fn new(kind: Kind, ty: HailType) -> Expr {
        Expr(Arc::new(Node { kind, ty }))
    }

    /// An expression made of others, each of which `value` reads as [`part`].
    pub fn of(value: expr::Expr, parts: Vec<Expr>) -> Result<Expr, TypeError> {
        let mut env = Env::default();
        for (i, expr) in parts.iter().enumerate() {
            env.bind(part(i), expr.ty().clone(), BTreeSet::new());
        }
        let ty = expr::check(&value, &env)?.ty().clone();
        Ok(Expr::new(Kind::Of(value, parts), ty))
    }

    pub fn literal(ty: HailType, value: Value) -> Result<Expr, TypeError> {
        Expr::of(expr::Expr::Literal(ty, value), vec![])
    }

    /// A function of [`functions`](crate::functions). If it does not take numbers of these types,
    /// they are converted to one that holds them all, as Hail 2 does.
    pub fn apply(function: &str, mut args: Vec<Expr>) -> Result<Expr, TypeError> {
        let types: Vec<HailType> = args.iter().map(|arg| arg.ty().clone()).collect();
        if functions::resolve(function, &types).is_none() {
            args = widened(args)?;
        }
        let parts = (0..args.len()).map(|i| expr::Expr::Field(part(i)));
        let value = expr::Expr::Apply(function.into(), parts.collect());
        Expr::of(value, args)
    }

    /// The branches can be numbers of different types, as the arguments of [`Expr::apply`] can.
    pub fn if_else(condition: Expr, then: Expr, otherwise: Expr) -> Result<Expr, TypeError> {
        let mut parts = widened(vec![then, otherwise])?;
        parts.push(condition);
        let [then, otherwise, condition] = [0, 1, 2].map(|i| expr::Expr::Field(part(i)));
        Expr::of(expr::Expr::if_else(condition, then, otherwise), parts)
    }

    /// A field of a struct.
    pub fn get_field(&self, name: &str) -> Result<Expr, TypeError> {
        let base = expr::Expr::Field(part(0));
        let value = expr::Expr::GetField(base.into(), name.into());
        Expr::of(value, vec![self.clone()])
    }

    /// `hl.agg.aggregator(args)`
    pub fn aggregate(aggregator: &str, args: Vec<Expr>) -> Result<Expr, Hail2Error> {
        if args.iter().any(Expr::aggregates) {
            return Err(Hail2Error::NotBuilt("an aggregation inside another"));
        }
        let types: Vec<HailType> = args.iter().map(|arg| arg.ty().clone()).collect();
        let Some(resolved) = aggregators::resolve(aggregator, &types) else {
            let name = aggregator.into();
            return Err(FrameError::NoSuchAggregator { name, types }.into());
        };
        let aggregation = Aggregation {
            aggregator: aggregator.into(),
            args,
            filter: None,
        };
        let ty = resolved.signature().result.clone();
        Ok(Expr::new(Kind::Aggregation(aggregation), ty))
    }

    /// `hl.agg.filter(condition, self)`: every aggregation in it, over the elements where the
    /// condition is true.
    pub fn filter(&self, condition: &Expr) -> Result<Expr, Hail2Error> {
        if condition.aggregates() {
            return Err(Hail2Error::NotBuilt("an aggregation inside another"));
        }
        if *condition.ty() != HailType::Bool {
            return Err(FrameError::BadCondition(condition.ty().clone()).into());
        }
        if !self.aggregates() {
            return Err(Hail2Error::NothingToFilter);
        }
        let kind = match &self.0.kind {
            Kind::Field(..) => unreachable!("a field does not aggregate"),
            Kind::Aggregation(aggregation) => {
                let filter = match aggregation.filter.clone() {
                    Some(filter) => Expr::apply("&", vec![condition.clone(), filter])?,
                    None => condition.clone(),
                };
                Kind::Aggregation(Aggregation {
                    filter: Some(filter),
                    ..aggregation.clone()
                })
            }
            Kind::Of(value, parts) => {
                let parts = parts.iter().map(|part| match part.aggregates() {
                    true => part.filter(condition),
                    false => Ok(part.clone()),
                });
                Kind::Of(value.clone(), parts.collect::<Result<_, _>>()?)
            }
        };
        Ok(Expr::new(kind, self.ty().clone()))
    }

    pub fn ty(&self) -> &HailType {
        &self.0.ty
    }

    /// Whether there is an aggregation in it.
    pub fn aggregates(&self) -> bool {
        match &self.0.kind {
            Kind::Field(..) => false,
            Kind::Aggregation(_) => true,
            Kind::Of(_, parts) => parts.iter().any(Expr::aggregates),
        }
    }
}

/// Numbers of different types, as numbers of one type that holds them all. Anything else is as it
/// was, for the type checker to reject.
fn widened(exprs: Vec<Expr>) -> Result<Vec<Expr>, TypeError> {
    let has = |ty: HailType| exprs.iter().any(|expr| *expr.ty() == ty);
    let to = if has(HailType::Float64) {
        (HailType::Float64, "to_float64")
    } else {
        (HailType::Int64, "to_int64")
    };
    let (ty, conversion) = to;
    let converts = |expr: &Expr| {
        *expr.ty() == ty
            || functions::resolve(conversion, std::slice::from_ref(expr.ty())).is_some()
    };
    if !has(ty.clone()) || !exprs.iter().all(converts) {
        return Ok(exprs);
    }
    let convert = |expr: Expr| {
        if *expr.ty() == ty {
            return Ok(expr);
        }
        let value = expr::Expr::apply(conversion, [expr::Expr::Field(part(0))]);
        Expr::of(value, vec![expr])
    };
    exprs.into_iter().map(convert).collect()
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Hail2Error {
    #[error(transparent)]
    Type(#[from] TypeError),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the dataset has no field {0}")]
    UnknownField(Name),
    #[error(
        "{0} is a field of another dataset, or of this one before a method changed it, which {1} \
         cannot read"
    )]
    OtherDataset(Name, &'static str),
    #[error("{0} is a field of the {1}, which {2} cannot read outside an aggregation")]
    OutOfScope(Name, Axis, &'static str),
    #[error("a filter of an aggregation was given an expression that has none")]
    NothingToFilter,
    #[error("{0} does not aggregate")]
    CannotAggregate(&'static str),
    #[error("{0} is already a field of the {1}")]
    NameInUse(Name, Axis),
    #[error("{0} is a key field, which cannot be replaced")]
    KeyReplaced(Name),
    #[error("{0} is not built yet")]
    NotBuilt(&'static str),
}

/// One of the three sets of fields that a matrix table has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Rows,
    Cols,
    Entries,
}

impl std::fmt::Display for Axis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Axis::Rows => "rows",
            Axis::Cols => "columns",
            Axis::Entries => "entries",
        })
    }
}

/// The roles that the frames of a matrix table have.
const ROW: &str = "row";
const COL: &str = "col";

/// Three frames that share two dimensions. The rows are sorted by their key, and the columns are in
/// any order.
#[derive(Clone, Debug)]
pub struct MatrixTable {
    rows: Frame,
    cols: Frame,
    entries: Frame,
    col_key: Vec<Name>,
}

/// A frame over one dimension, sorted by its key if it has one.
#[derive(Clone, Debug)]
pub struct Table {
    rows: Frame,
}

impl MatrixTable {
    /// A matrix table of stored frames, over the roles `row` and `col`.
    pub fn new(
        rows: Frame,
        cols: Frame,
        entries: Frame,
        col_key: Vec<Name>,
    ) -> Result<MatrixTable, Hail2Error> {
        let mt = MatrixTable {
            rows,
            cols,
            entries,
            col_key,
        };
        mt.check()?;
        Ok(mt)
    }

    /// Whether every field has a name of its own, and every column key is a field.
    fn check(&self) -> Result<(), Hail2Error> {
        let mut known = BTreeSet::new();
        for axis in [Axis::Rows, Axis::Cols, Axis::Entries] {
            for (name, _) in self.frame(axis).fields() {
                if !known.insert(name) {
                    return Err(Hail2Error::NameInUse(name.clone(), axis));
                }
            }
        }
        let missing = |name: &&Name| self.cols.field(name).is_none();
        match self.col_key.iter().find(missing) {
            Some(name) => Err(Hail2Error::UnknownField(name.clone())),
            None => Ok(()),
        }
    }

    /// A field of the rows, the columns or the entries, which have no name in common.
    pub fn field(&self, name: &str) -> Result<Expr, Hail2Error> {
        let find = |axis: &Axis| match self.frame(*axis).field(name) {
            Some(FieldType::Value(ty)) => {
                let field = Kind::Field(self.frame(*axis).clone(), name.into());
                Some(Expr::new(field, ty.clone()))
            }
            _ => None,
        };
        let found = EVERY_AXIS.iter().find_map(find);
        found.ok_or_else(|| Hail2Error::UnknownField(name.into()))
    }

    /// New row fields, or new values for old ones. An aggregation is over the entries of a row.
    pub fn annotate_rows(&self, fields: &[(Name, Expr)]) -> Result<MatrixTable, Hail2Error> {
        self.annotate(Axis::Rows, fields, "annotate_rows")
    }

    /// New column fields. An aggregation is over the entries of a column.
    pub fn annotate_cols(&self, fields: &[(Name, Expr)]) -> Result<MatrixTable, Hail2Error> {
        self.annotate(Axis::Cols, fields, "annotate_cols")
    }

    /// New entry fields, which can read those of the row and the column.
    pub fn annotate_entries(&self, fields: &[(Name, Expr)]) -> Result<MatrixTable, Hail2Error> {
        self.annotate(Axis::Entries, fields, "annotate_entries")
    }

    /// The rows where `keep` is true, or if `keep_matches` is false those where it is false. A row
    /// where it is `NA` is dropped either way.
    pub fn filter_rows(&self, keep: &Expr, keep_matches: bool) -> Result<MatrixTable, Hail2Error> {
        self.filter(Axis::Rows, keep, keep_matches, "filter_rows")
    }

    pub fn filter_cols(&self, keep: &Expr, keep_matches: bool) -> Result<MatrixTable, Hail2Error> {
        self.filter(Axis::Cols, keep, keep_matches, "filter_cols")
    }

    /// Another key for the columns, or none. They stay in the order they have.
    pub fn key_cols_by(&self, key: &[Name]) -> Result<MatrixTable, Hail2Error> {
        MatrixTable::new(
            self.rows.clone(),
            self.cols.clone(),
            self.entries.clone(),
            key.to_vec(),
        )
    }

    pub fn rows(&self) -> Table {
        Table {
            rows: self.rows.clone(),
        }
    }

    /// The column fields, sorted by the column key if there is one.
    pub fn cols(&self) -> Result<Table, Hail2Error> {
        let cols = &self.cols;
        if self.col_key.is_empty() {
            return Ok(Table { rows: cols.clone() });
        }
        let up = unused(cols, "up");
        let sorted = match cols.sort(&self.col_key, &up) {
            Err(FrameError::NotSortable(..)) => {
                let key = "cols() with a column key that is not of bools, integers or strings";
                return Err(Hail2Error::NotBuilt(key));
            }
            sorted => sorted?,
        };
        let fields = cols.fields().map(|(name, _)| copy("F", name)).collect();
        Ok(Table {
            rows: compute(vec![input("F", &sorted)], &[COL], fields)?,
        })
    }

    fn frame(&self, axis: Axis) -> &Frame {
        match axis {
            Axis::Rows => &self.rows,
            Axis::Cols => &self.cols,
            Axis::Entries => &self.entries,
        }
    }

    fn with(&self, axis: Axis, frame: Frame) -> MatrixTable {
        let mut mt = self.clone();
        match axis {
            Axis::Rows => mt.rows = frame,
            Axis::Cols => mt.cols = frame,
            Axis::Entries => mt.entries = frame,
        }
        mt
    }

    fn is_key(&self, axis: Axis, name: &Name) -> bool {
        match axis {
            Axis::Rows => {
                let mut kinds = self.rows.roles().values().map(Dimension::kind);
                kinds.any(|DimensionKind::Discrete { key, .. }| {
                    matches!(key, Key::Fields(key) if key.contains(name))
                })
            }
            Axis::Cols => self.col_key.contains(name),
            Axis::Entries => false,
        }
    }

    fn annotate(
        &self,
        axis: Axis,
        fields: &[(Name, Expr)],
        method: &'static str,
    ) -> Result<MatrixTable, Hail2Error> {
        for (name, _) in fields {
            if self.is_key(axis, name) {
                return Err(Hail2Error::KeyReplaced(name.clone()));
            }
        }
        let mt = self.with(axis, self.annotated(axis, fields, method)?);
        mt.check()?;
        Ok(mt)
    }

    fn filter(
        &self,
        axis: Axis,
        keep: &Expr,
        keep_matches: bool,
        method: &'static str,
    ) -> Result<MatrixTable, Hail2Error> {
        let old = self.frame(axis);
        // A condition that aggregates is a field for as long as it takes to filter.
        let (of, keep) = if !keep.aggregates() {
            let keep = self.located(keep, &[axis], method, &mut Vec::new())?;
            let of_this = |field: &FieldRef| Ok(expr::Expr::field(THIS, &field.field));
            (old.clone(), keep.replace::<FrameError>(&of_this)?)
        } else {
            let name = unused(old, "keep");
            let of = self.annotated(axis, &[(name.clone(), keep.clone())], method)?;
            (of, expr::Expr::field(THIS, &name))
        };
        let keep = if keep_matches {
            keep
        } else {
            expr::Expr::apply("~", [keep])
        };
        let up = unused(&of, "up");
        let filtered = of.compact(&keep, &up)?;

        let role = if axis == Axis::Rows { ROW } else { COL };
        let fields = old.fields().map(|(name, _)| copy("F", name)).collect();
        let fields = compute(vec![input("F", &filtered)], &[role], fields)?;
        let mut gathered = input("E", &self.entries);
        let through = Subscript::Through(FieldRef::new("F", &up));
        gathered.at.insert(role.into(), through);
        let inputs = vec![
            input("F", &filtered),
            input("O", self.other(axis)),
            gathered,
        ];
        let entries = self.entries.fields().map(|(name, _)| copy("E", name));
        let entries = compute(inputs, &[ROW, COL], entries.collect())?;
        Ok(self.with(axis, fields).with(Axis::Entries, entries))
    }

    /// The frame that has the dimension this one does not.
    fn other(&self, axis: Axis) -> &Frame {
        match axis {
            Axis::Rows => &self.cols,
            _ => &self.rows,
        }
    }

    /// The fields of an axis with some more, or with other values.
    fn annotated(
        &self,
        axis: Axis,
        fields: &[(Name, Expr)],
        method: &'static str,
    ) -> Result<Frame, Hail2Error> {
        let (scope, to): (&[Axis], &[&str]) = match axis {
            Axis::Rows => (&[Axis::Rows], &[ROW]),
            Axis::Cols => (&[Axis::Cols], &[COL]),
            Axis::Entries => (&EVERY_AXIS, &[ROW, COL]),
        };
        let mut aggregations = Vec::new();
        let mut new = Vec::new();
        for (i, (name, value)) in fields.iter().enumerate() {
            if fields[..i].iter().any(|(other, _)| other == name) {
                return Err(FrameError::RepeatedName(name.clone()).into());
            }
            let value = self.located(value, scope, method, &mut aggregations)?;
            new.push((name.clone(), None, term([value])));
        }

        let read = |axis: &Axis| input(axis.input(), self.frame(*axis));
        let mut inputs: Vec<Input> = scope.iter().map(read).collect();
        if !aggregations.is_empty() {
            if axis == Axis::Entries {
                return Err(Hail2Error::CannotAggregate(method));
            }
            let outputs = aggregations
                .into_iter()
                .enumerate()
                .map(|(i, aggregation)| {
                    let body = Body::Term(Term {
                        args: aggregation.args,
                        weight: aggregation.filter,
                    });
                    (result(i).field, Some(aggregation.aggregator), body)
                });
            let outputs = outputs.collect();
            let inputs_of_all = EVERY_AXIS.iter().map(read).collect();
            inputs.push(input(AGGREGATED, &compute(inputs_of_all, to, outputs)?));
        }

        let mut outputs = Vec::new();
        for (name, _) in self.frame(axis).fields() {
            let replaced = new.iter().position(|(other, ..)| other == name);
            outputs.push(match replaced {
                Some(i) => new.remove(i),
                None => copy(axis.input(), name),
            });
        }
        outputs.extend(new);
        Ok(compute(inputs, to, outputs)?)
    }

    /// An expression as a statement of this matrix table reads it, outside an aggregation from the
    /// frames of `scope` only. Its aggregations are added to a list, unless they are there already.
    fn located(
        &self,
        expr: &Expr,
        scope: &[Axis],
        method: &'static str,
        aggregations: &mut Vec<Aggregation<expr::Expr>>,
    ) -> Result<expr::Expr, Hail2Error> {
        match &expr.0.kind {
            Kind::Field(frame, name) => {
                let mut axes = EVERY_AXIS.into_iter();
                let axis = axes.find(|axis| self.frame(*axis) == frame);
                let axis = axis.ok_or_else(|| Hail2Error::OtherDataset(name.clone(), method))?;
                if !scope.contains(&axis) {
                    return Err(Hail2Error::OutOfScope(name.clone(), axis, method));
                }
                Ok(expr::Expr::field(axis.input(), name))
            }
            Kind::Aggregation(aggregation) => {
                // There is no aggregation in its arguments, so nothing is added to the list.
                let mut every = |expr: &Expr| self.located(expr, &EVERY_AXIS, method, aggregations);
                let args = aggregation.args.iter().map(&mut every);
                let args = args.collect::<Result<_, _>>()?;
                let aggregation = Aggregation {
                    aggregator: aggregation.aggregator.clone(),
                    args,
                    filter: aggregation.filter.as_ref().map(every).transpose()?,
                };
                let known = aggregations.iter().position(|other| *other == aggregation);
                let i = known.unwrap_or_else(|| {
                    aggregations.push(aggregation);
                    aggregations.len() - 1
                });
                Ok(expr::Expr::Field(result(i)))
            }
            Kind::Of(value, parts) => {
                let parts = parts
                    .iter()
                    .map(|expr| self.located(expr, scope, method, aggregations))
                    .collect::<Result<Vec<_>, _>>()?;
                value.replace(&|field| {
                    let i = (0..parts.len()).find(|i| part(*i) == *field);
                    Ok(parts[i.expect("it is well typed")].clone())
                })
            }
        }
    }
}

impl Table {
    pub fn collect(&self) -> Action {
        Action::Collect(self.rows.clone())
    }
}

const EVERY_AXIS: [Axis; 3] = [Axis::Rows, Axis::Cols, Axis::Entries];

impl Axis {
    /// What a statement calls the frame.
    fn input(self) -> &'static str {
        match self {
            Axis::Rows => "R",
            Axis::Cols => "C",
            Axis::Entries => "E",
        }
    }
}

type Output = (Name, Option<Name>, Body<expr::Expr>);

fn term<const N: usize>(args: [expr::Expr; N]) -> Body<expr::Expr> {
    Body::Term(Term {
        args: args.into(),
        weight: None,
    })
}

fn copy(input: &str, field: &Name) -> Output {
    let value = term([expr::Expr::field(input, field)]);
    (field.clone(), None, value)
}

/// A frame read at the variable each of its roles is called.
fn input(name: &str, frame: &Frame) -> Input {
    let roles = frame.roles().keys();
    Input {
        name: name.into(),
        frame: frame.clone(),
        at: roles
            .map(|role| (role.clone(), Subscript::Var(role.clone())))
            .collect(),
    }
}

/// The frame over the roles `to` that a statement computes. A variable is called by its role, and
/// reduced if `to` does not have it.
fn compute(inputs: Vec<Input>, to: &[&str], outputs: Vec<Output>) -> Result<Frame, FrameError> {
    let over = |role: &str| {
        let mut read = inputs
            .iter()
            .filter(|input| input.at.get(role) == Some(&Subscript::Var(role.into())));
        Some((Name::from(role), read.next()?.frame.roles()[role].clone()))
    };
    let vars: Vec<(Name, Dimension)> = [ROW, COL].into_iter().filter_map(over).collect();
    let is_kept = |var: &Name| to.contains(&&**var);
    let reduced = vars.iter().filter(|(var, _)| !is_kept(var));
    let clauses = reduced
        .map(|(var, _)| (var.clone(), Clause::Reduce))
        .collect();
    let to = to
        .iter()
        .map(|&role| (role.into(), Subscript::Var(role.into())));
    let to = to.collect();
    let (values, outputs) = outputs
        .into_iter()
        .map(|(name, aggregator, body)| (body, (name, aggregator)))
        .unzip();
    Frame::index(Statement {
        branches: vec![Branch {
            vars,
            inputs,
            clauses,
            values,
            to,
        }],
        outputs,
    })
}

/// A name that no field of the frame has.
fn unused(frame: &Frame, name: &str) -> Name {
    let mut unused = name.to_string();
    while frame.field(&unused).is_some() {
        unused.push('_');
    }
    unused.into()
}
