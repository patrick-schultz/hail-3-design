//! The Hail 2 layer: tables and matrix tables as Hail 2 defines them, each method emitting
//! unscheduled frames.
//!
//! A method that filters emits a Compact, and a gather of the entries through its index field.
//! `restrict` moves both to where they belong, so nothing here tries to emit few frames.
//!
//! Not built yet: globals; filtered entries; most methods; the methods of [`Table`]; aggregations
//! inside aggregations.

use std::collections::BTreeSet;
use std::convert::Infallible;

use crate::expr::{self, FieldRef};
use crate::frames::{
    Action, Body, Branch, Clause, Dimension, DimensionKind, Frame, FrameError, Input, Key,
    Statement, Subscript, THIS, Term,
};
use crate::types::Name;

/// A Hail 2 expression: one over the fields of a dataset, which it reads as [`THIS`], and over the
/// results of the aggregations in it. So there is no aggregation inside another.
#[derive(Clone, Debug)]
pub struct Expr {
    value: expr::Expr,
    aggregations: Vec<Aggregation>,
}

/// An aggregator with its arguments, over the elements where `filter` is true.
#[derive(Clone, Debug, PartialEq)]
pub struct Aggregation {
    pub aggregator: Name,
    pub args: Vec<expr::Expr>,
    pub filter: Option<expr::Expr>,
}

const AGGREGATED: &str = "agg";

/// What [`Expr::value`] calls the result of its aggregation `i`.
pub fn result(i: usize) -> FieldRef {
    FieldRef::new(AGGREGATED, &format!("a{i}"))
}

impl Expr {
    /// A field of the dataset. Its rows, columns and entries have no name in common.
    pub fn field(name: &str) -> Expr {
        expr::Expr::field(THIS, name).into()
    }

    /// `hl.agg.filter(filter, hl.agg.aggregator(args))`
    pub fn aggregate<const N: usize>(
        aggregator: &str,
        args: [expr::Expr; N],
        filter: Option<expr::Expr>,
    ) -> Expr {
        Expr {
            value: expr::Expr::Field(result(0)),
            aggregations: vec![Aggregation {
                aggregator: aggregator.into(),
                args: args.into(),
                filter,
            }],
        }
    }

    /// An expression made of others. An aggregation that several of them have is computed once.
    pub fn combine<const N: usize>(
        exprs: [Expr; N],
        build: impl FnOnce([expr::Expr; N]) -> expr::Expr,
    ) -> Expr {
        let mut aggregations = Vec::new();
        let values = exprs.map(|expr| expr.over(&mut aggregations));
        Expr {
            value: build(values),
            aggregations,
        }
    }

    /// An expression that reads the results of its aggregations as [`result`] says.
    pub fn from_parts(value: expr::Expr, aggregations: Vec<Aggregation>) -> Expr {
        Expr {
            value,
            aggregations,
        }
    }

    /// The value, with its aggregations moved into a list that may have some of them already.
    fn over(&self, aggregations: &mut Vec<Aggregation>) -> expr::Expr {
        let places = self.aggregations.iter().map(|aggregation| {
            let known = aggregations.iter().position(|other| other == aggregation);
            known.unwrap_or_else(|| {
                aggregations.push(aggregation.clone());
                aggregations.len() - 1
            })
        });
        let places: Vec<FieldRef> = places.map(result).collect();
        let moved = |field: &FieldRef| {
            let mut numbered = places.iter().enumerate();
            let place = numbered.find(|(i, _)| *field == result(*i));
            Ok::<_, Infallible>(place.map_or(field, |(_, place)| place).clone())
        };
        match self.value.rename(&moved) {
            Ok(value) => value,
        }
    }

    pub fn value(&self) -> &expr::Expr {
        &self.value
    }

    pub fn aggregations(&self) -> &[Aggregation] {
        &self.aggregations
    }
}

impl From<expr::Expr> for Expr {
    fn from(value: expr::Expr) -> Expr {
        Expr {
            value,
            aggregations: vec![],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Hail2Error {
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the dataset has no field {0}")]
    UnknownField(Name),
    #[error("{0} is a field of the {1}, which {2} cannot read outside an aggregation")]
    OutOfScope(Name, Axis, &'static str),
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

    /// The column fields. Hail 2 sorts them by the column key, so for now there can be none.
    pub fn cols(&self) -> Result<Table, Hail2Error> {
        if self.col_key.is_empty() {
            return Ok(Table {
                rows: self.cols.clone(),
            });
        }
        let sort =
            "sorting columns by their key, which cols() does unless key_cols_by() removed it,";
        Err(Hail2Error::NotBuilt(sort))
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
        let (of, keep) = if keep.aggregations.is_empty() {
            self.located(&keep.value, &[axis], method)?;
            (old.clone(), keep.value.clone())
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
            let value = value.over(&mut aggregations);
            new.push((
                name.clone(),
                None,
                term([self.located(&value, scope, method)?]),
            ));
        }

        let read = |axis: &Axis| input(axis.input(), self.frame(*axis));
        let mut inputs: Vec<Input> = scope.iter().map(read).collect();
        if !aggregations.is_empty() {
            if axis == Axis::Entries {
                return Err(Hail2Error::CannotAggregate(method));
            }
            let every = |expr: &expr::Expr| self.located(expr, &EVERY_AXIS, method);
            let outputs = aggregations.iter().enumerate().map(|(i, aggregation)| {
                let args = aggregation.args.iter().map(every);
                let body = Body::Term(Term {
                    args: args.collect::<Result<_, _>>()?,
                    weight: aggregation.filter.as_ref().map(every).transpose()?,
                });
                Ok((result(i).field, Some(aggregation.aggregator.clone()), body))
            });
            let outputs = outputs.collect::<Result<_, Hail2Error>>()?;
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

    /// An expression with each field read from the frame it is in, which has to be one of `scope`.
    fn located(
        &self,
        expr: &expr::Expr,
        scope: &[Axis],
        method: &'static str,
    ) -> Result<expr::Expr, Hail2Error> {
        expr.rename(&|field| {
            if &*field.input == AGGREGATED {
                return Ok(field.clone());
            }
            let has = |axis: &&Axis| self.frame(**axis).field(&field.field).is_some();
            let axis = EVERY_AXIS.iter().find(has);
            let axis = axis.ok_or_else(|| Hail2Error::UnknownField(field.field.clone()))?;
            if !scope.contains(axis) {
                return Err(Hail2Error::OutOfScope(field.field.clone(), *axis, method));
            }
            Ok(FieldRef::new(axis.input(), &field.field))
        })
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
