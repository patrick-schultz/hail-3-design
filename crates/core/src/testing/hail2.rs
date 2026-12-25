//! A reference model of Hail 2's matrix tables, the methods as values, and generated pipelines.
//!
//! The model is a list of rows, a list of columns and a grid of entries, and each method is a loop
//! over them. It shares expressions and aggregators with the frames, and nothing else.

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::exprs::{self, Shape};
use super::frames::{Dataset, sort_key};
use super::{Choices, values};
use crate::aggregators::{self, Groups};
use crate::expr::{self, Env, FieldRef, TypedExpr, check, eval};
use crate::frames::{FieldType, Frame, SourceId, THIS};
use crate::hail2::{Aggregation, Axis, Expr, Hail2Error, MatrixTable, part};
use crate::model::{ModelField, ModelFrame};
use crate::types::{HailType, Name, Value, from_arrow, to_arrow};

/// A Hail 2 expression that knows its fields by name, as [`THIS`], so that it can be over any matrix
/// table that has them. It reads the results of its aggregations as [`result`] says.
#[derive(Clone, Debug)]
pub struct Named {
    value: expr::Expr,
    aggregations: Vec<Aggregation<expr::Expr>>,
}

fn result(i: usize) -> FieldRef {
    FieldRef::new("agg", &i.to_string())
}

impl From<expr::Expr> for Named {
    fn from(value: expr::Expr) -> Named {
        Named {
            value,
            aggregations: vec![],
        }
    }
}

impl Named {
    /// `hl.agg.filter(filter, hl.agg.aggregator(args))`
    pub fn aggregate<const N: usize>(
        aggregator: &str,
        args: [expr::Expr; N],
        filter: Option<expr::Expr>,
    ) -> Named {
        Named {
            value: expr::Expr::Field(result(0)),
            aggregations: vec![Aggregation {
                aggregator: aggregator.into(),
                args: args.into(),
                filter,
            }],
        }
    }

    /// # Errors
    ///
    /// If the matrix table does not have a field, or it has another type.
    pub fn of(&self, mt: &MatrixTable) -> Result<Expr, Hail2Error> {
        let aggregated = self.aggregations.iter().map(|aggregation| {
            let value = |expr: &expr::Expr| over(mt, expr, &[]);
            let args = aggregation.args.iter().map(value).collect::<Result<_, _>>();
            let aggregated = Expr::aggregate(&aggregation.aggregator, args?)?;
            match &aggregation.filter {
                Some(filter) => aggregated.filter(&value(filter)?),
                None => Ok(aggregated),
            }
        });
        let aggregated = aggregated.collect::<Result<Vec<_>, _>>()?;
        over(mt, &self.value, &aggregated)
    }
}

fn over(mt: &MatrixTable, value: &expr::Expr, results: &[Expr]) -> Result<Expr, Hail2Error> {
    let parts = RefCell::new(Vec::new());
    let value = value.replace(&|field| {
        let found = (0..results.len()).find(|i| result(*i) == *field);
        let expr = match found {
            Some(i) => results[i].clone(),
            None => mt.field(&field.field)?,
        };
        parts.borrow_mut().push(expr);
        let last = parts.borrow().len() - 1;
        Ok::<_, Hail2Error>(expr::Expr::Field(part(last)))
    })?;
    Ok(Expr::of(value, parts.into_inner())?)
}

/// A method of a matrix table that returns another.
#[derive(Clone, Debug)]
pub enum Method {
    Annotate(Axis, Vec<(Name, Named)>),
    /// The coordinates that match the condition, or those that do not.
    Filter(Axis, Named, bool),
    KeyColsBy(Vec<Name>),
}

impl Method {
    /// # Errors
    ///
    /// If the pipeline is not one that Hail 2 accepts, or it is not built yet.
    pub fn call(&self, mt: &MatrixTable) -> Result<MatrixTable, Hail2Error> {
        match self {
            Method::Annotate(axis, fields) => {
                let fields = fields
                    .iter()
                    .map(|(name, value)| Ok((name.clone(), value.of(mt)?)));
                let fields = fields.collect::<Result<Vec<_>, Hail2Error>>()?;
                match axis {
                    Axis::Rows => mt.annotate_rows(&fields),
                    Axis::Cols => mt.annotate_cols(&fields),
                    Axis::Entries => mt.annotate_entries(&fields),
                }
            }
            Method::Filter(Axis::Rows, keep, matches) => mt.filter_rows(&keep.of(mt)?, *matches),
            Method::Filter(Axis::Cols, keep, matches) => mt.filter_cols(&keep.of(mt)?, *matches),
            Method::Filter(Axis::Entries, ..) => Err(Hail2Error::NotBuilt("filter_entries")),
            Method::KeyColsBy(key) => mt.key_cols_by(key),
        }
    }
}

/// The dataset as a matrix table, with no column key.
///
/// # Panics
///
/// If its frames are not those of one.
pub fn matrix_table(dataset: &Dataset) -> MatrixTable {
    let [rows, cols, entries] = [&dataset.rows, &dataset.cols, &dataset.entries];
    MatrixTable::new(rows.clone(), cols.clone(), entries.clone(), vec![])
        .expect("three frames that share their dimensions")
}

type Fields = BTreeMap<Name, Value>;

/// What a matrix table holds.
#[derive(Clone, Debug)]
pub struct Reference {
    types: [Vec<(Name, HailType)>; 3],
    rows: Vec<Fields>,
    cols: Vec<Fields>,
    /// By row and then by column.
    entries: Vec<Vec<Fields>>,
    col_key: Vec<Name>,
}

fn place(axis: Axis) -> usize {
    match axis {
        Axis::Rows => 0,
        Axis::Cols => 1,
        Axis::Entries => 2,
    }
}

impl Reference {
    /// # Panics
    ///
    /// If a stored field is an index field.
    pub fn new(dataset: &Dataset) -> Reference {
        let source = SourceId {
            path: "mt".into(),
            version: "1".into(),
        };
        let types = |frame: &Frame| {
            let fields = frame.fields().map(|(name, ty)| match ty {
                FieldType::Value(ty) => (name.clone(), ty.clone()),
                FieldType::Index(_) => panic!("{name} is an index field"),
            });
            fields.collect()
        };
        let cell = |frame: &ModelFrame, cell: usize| -> Fields {
            let fields = frame.fields.iter().map(|(name, field)| match field {
                ModelField::Values(values) => (name.clone(), values[cell].clone()),
                ModelField::Index(_) => panic!("{name} is an index field"),
            });
            fields.collect()
        };
        let [rows, cols, entries] =
            ["R", "C", "E"].map(|name| dataset.read(&source, &Name::from(name)));
        let (n_rows, n_cols) = (dataset.extent("row"), dataset.extent("col"));
        Reference {
            types: [
                types(&dataset.rows),
                types(&dataset.cols),
                types(&dataset.entries),
            ],
            rows: (0..n_rows).map(|r| cell(&rows, r)).collect(),
            cols: (0..n_cols).map(|c| cell(&cols, c)).collect(),
            // The roles of a model frame are in the order of their names.
            entries: (0..n_rows)
                .map(|r| {
                    (0..n_cols)
                        .map(|c| cell(&entries, c * n_rows + r))
                        .collect()
                })
                .collect(),
            col_key: vec![],
        }
    }

    pub fn fields(&self, axis: Axis) -> &[(Name, HailType)] {
        &self.types[place(axis)]
    }

    /// The fields of the rows or of the columns, as [`eval`](crate::model::eval) gives them. The
    /// columns are sorted by their key.
    pub fn table(&self, axis: Axis) -> ModelFrame {
        let (role, mut table) = match axis {
            Axis::Rows => ("row", self.rows.clone()),
            _ => ("col", self.cols.clone()),
        };
        // A stable sort by the last field first is a sort by all of them.
        for name in self.col_key.iter().rev().filter(|_| axis == Axis::Cols) {
            table.sort_by(|a, b| a[name].sort_order(&b[name]));
        }
        let fields = self.fields(axis).iter().map(|(name, _)| {
            let values = table.iter().map(|fields| fields[name].clone());
            (name.clone(), ModelField::Values(values.collect()))
        });
        ModelFrame {
            extents: [(role.into(), table.len())].into(),
            fields: fields.collect(),
        }
    }

    fn check(&self, expr: &expr::Expr, results: &[HailType]) -> TypedExpr {
        let mut env = Env::default();
        for (name, ty) in self.types.iter().flatten() {
            env.bind(FieldRef::new(THIS, name), ty.clone(), [].into());
        }
        for (i, ty) in results.iter().enumerate() {
            env.bind(result(i), ty.clone(), [].into());
        }
        check(expr, &env).expect("a well-typed expression")
    }

    /// The value of an expression, where `at` are the fields in scope and `over` those of each entry
    /// that its aggregations are over.
    fn value(&self, expr: &Named, at: &Fields, over: &[Fields]) -> (HailType, Value) {
        let results = expr.aggregations.iter();
        let (types, results): (Vec<_>, Vec<_>) =
            results.map(|one| self.aggregate(one, over)).unzip();
        let value = self.check(&expr.value, &types);
        let field = |field: &FieldRef| match &*field.input {
            THIS => at[&field.field].clone(),
            _ => {
                let i = (0..results.len()).find(|i| result(*i) == *field);
                results[i.expect("one of its aggregations")].clone()
            }
        };
        let evaluated = eval(&value, &field).expect("nothing raises");
        (value.ty().clone(), evaluated)
    }

    fn aggregate(
        &self,
        aggregation: &Aggregation<expr::Expr>,
        over: &[Fields],
    ) -> (HailType, Value) {
        let args = aggregation.args.iter().map(|arg| self.check(arg, &[]));
        let args: Vec<TypedExpr> = args.collect();
        let types: Vec<HailType> = args.iter().map(|arg| arg.ty().clone()).collect();
        let aggregator = aggregators::resolve(&aggregation.aggregator, &types);
        let aggregator = aggregator.expect("a known aggregator");
        let filter = aggregation.filter.as_ref();
        let filter = filter.map(|filter| self.check(filter, &[]));
        let mut state = aggregator.state();
        for entry in over {
            let value = |expr: &TypedExpr| {
                eval(expr, &|field| entry[&field.field].clone()).expect("nothing raises")
            };
            if filter.as_ref().map(value).unwrap_or(Value::Bool(true)) != Value::Bool(true) {
                continue;
            }
            let args = args.iter().map(|arg| to_arrow(arg.ty(), &[value(arg)]));
            let args: Vec<_> = args.collect();
            let updated = state.update(&args, Groups::Explicit(&[0]), None, 1);
            updated.expect("the arguments have the types it takes");
        }
        let ty = aggregator.signature().result.clone();
        let finished = from_arrow(&ty, state.finish(1).as_ref()).remove(0);
        (ty, finished)
    }

    /// Every field that an entry can read.
    fn all(&self, r: usize, c: usize) -> Fields {
        let parts = [&self.rows[r], &self.cols[c], &self.entries[r][c]];
        parts
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// The entries of each row or column, or none for each entry.
    fn groups(&self, axis: Axis) -> Vec<(Fields, Vec<Fields>)> {
        let (rows, cols) = (0..self.rows.len(), 0..self.cols.len());
        match axis {
            Axis::Rows => rows
                .map(|r| {
                    let over = cols.clone().map(|c| self.all(r, c)).collect();
                    (self.rows[r].clone(), over)
                })
                .collect(),
            Axis::Cols => cols
                .map(|c| {
                    let over = rows.clone().map(|r| self.all(r, c)).collect();
                    (self.cols[c].clone(), over)
                })
                .collect(),
            Axis::Entries => rows
                .flat_map(|r| cols.clone().map(move |c| (r, c)))
                .map(|(r, c)| (self.all(r, c), vec![]))
                .collect(),
        }
    }

    #[must_use]
    pub fn call(&self, method: &Method) -> Reference {
        let mut new = self.clone();
        match method {
            Method::Annotate(axis, fields) => {
                let groups = self.groups(*axis);
                for (name, expr) in fields {
                    // An expression has a type even if there is nothing to evaluate it at.
                    let ty = self.type_of(expr);
                    let types = &mut new.types[place(*axis)];
                    match types.iter_mut().find(|(other, _)| other == name) {
                        Some((_, old)) => *old = ty,
                        None => types.push((name.clone(), ty)),
                    }
                    for (i, (at, over)) in groups.iter().enumerate() {
                        let (_, value) = self.value(expr, at, over);
                        let cell = match axis {
                            Axis::Rows => &mut new.rows[i],
                            Axis::Cols => &mut new.cols[i],
                            Axis::Entries => {
                                let n = self.cols.len();
                                &mut new.entries[i / n][i % n]
                            }
                        };
                        cell.insert(name.clone(), value);
                    }
                }
            }
            Method::Filter(axis, keep, matches) => {
                let groups = self.groups(*axis);
                let kept: Vec<bool> = groups
                    .iter()
                    .map(|(at, over)| self.value(keep, at, over).1 == Value::Bool(*matches))
                    .collect();
                if *axis == Axis::Rows {
                    retain(&mut new.rows, &kept);
                    retain(&mut new.entries, &kept);
                } else {
                    retain(&mut new.cols, &kept);
                    new.entries.iter_mut().for_each(|row| retain(row, &kept));
                }
            }
            Method::KeyColsBy(key) => new.col_key.clone_from(key),
        }
        new
    }

    fn type_of(&self, expr: &Named) -> HailType {
        let results = expr.aggregations.iter();
        let results: Vec<_> = results.map(|one| self.aggregate(one, &[]).0).collect();
        self.check(&expr.value, &results).ty().clone()
    }
}

fn retain<T>(items: &mut Vec<T>, kept: &[bool]) {
    let mut kept = kept.iter();
    items.retain(|_| *kept.next().expect("one for each"));
}

const SHAPE: Shape = Shape {
    depth: 2,
    may_raise: false,
};

/// A pipeline of up to six methods, all of them accepted.
pub fn pipeline(choices: &mut Choices, dataset: &Dataset) -> Vec<Method> {
    let mut reference = Reference::new(dataset);
    let mut methods = Vec::new();
    for step in 0..=choices.below(6) {
        let method = method(choices, &reference, step);
        reference = reference.call(&method);
        methods.push(method);
    }
    methods
}

fn method(choices: &mut Choices, on: &Reference, step: usize) -> Method {
    if choices.one_in(6) {
        return Method::KeyColsBy(sort_key(choices, on.fields(Axis::Cols)));
    }
    if choices.below(2) == 1 {
        let axis = *choices.pick(&[Axis::Rows, Axis::Cols]);
        let keep = value(choices, on, axis, &HailType::Bool);
        return Method::Filter(axis, keep, !choices.one_in(4));
    }
    let axis = *choices.pick(&[Axis::Rows, Axis::Cols, Axis::Entries]);
    let field = |choices: &mut Choices, i: usize| {
        let known: Vec<&(Name, HailType)> = on
            .fields(axis)
            .iter()
            .filter(|(name, _)| **name != *"rid" && !on.col_key.contains(name))
            .collect();
        // Mostly a new field, and sometimes another value for one there is.
        let old = (choices.one_in(4) && i == 0).then(|| choices.pick(&known).0.clone());
        let name = old.unwrap_or_else(|| format!("x{step}_{i}").into());
        let ty = if choices.below(2) == 1 {
            HailType::Float64
        } else {
            values::hail_type(choices, 0)
        };
        (name, value(choices, on, axis, &ty))
    };
    Method::Annotate(
        axis,
        (0..=choices.below(2)).map(|i| field(choices, i)).collect(),
    )
}

/// An expression at a row, a column or an entry, with up to three aggregations, some the same.
fn value(choices: &mut Choices, on: &Reference, axis: Axis, ty: &HailType) -> Named {
    let read = |axes: &[Axis]| -> Vec<(FieldRef, HailType)> {
        let fields = axes.iter().flat_map(|axis| on.fields(*axis));
        fields
            .map(|(name, ty)| (FieldRef::new(THIS, name), ty.clone()))
            .collect()
    };
    let every = read(&[Axis::Entries, Axis::Rows, Axis::Cols]);
    if axis == Axis::Entries {
        return exprs::expr(choices, &every, ty, SHAPE).into();
    }
    let mut scope = read(&[axis]);
    let mut aggregations: Vec<Aggregation<expr::Expr>> = Vec::new();
    for i in 0..choices.below(4) {
        if i > 0 && choices.one_in(4) {
            let same = choices.pick(&aggregations).clone();
            let ty = on.aggregate(&same, &[]).0;
            scope.push((result(i), ty));
            aggregations.push(same);
            continue;
        }
        let numbers = [HailType::Int32, HailType::Float64, HailType::Int64];
        let (aggregator, args) = if choices.below(3) == 0 {
            ("count", vec![])
        } else {
            let arg = choices.pick(&numbers).clone();
            let name = *choices.pick(&["sum", "mean"]);
            (name, vec![exprs::expr(choices, &every, &arg, SHAPE)])
        };
        let filter =
            (choices.below(2) == 1).then(|| exprs::expr(choices, &every, &HailType::Bool, SHAPE));
        let aggregation = Aggregation {
            aggregator: aggregator.into(),
            args,
            filter,
        };
        let ty = on.aggregate(&aggregation, &[]).0;
        // Twice, so that an expression is likely to use it.
        let field = result(i);
        scope.extend([(field.clone(), ty.clone()), (field, ty)]);
        aggregations.push(aggregation);
    }
    let value = exprs::expr(choices, &scope, ty, SHAPE);
    Named {
        value,
        aggregations,
    }
}

pub fn annotate(axis: Axis, name: &str, value: impl Into<Named>) -> Method {
    Method::Annotate(axis, vec![(name.into(), value.into())])
}

pub fn keep(axis: Axis, condition: impl Into<Named>) -> Method {
    Method::Filter(axis, condition.into(), true)
}

pub fn field(name: &str) -> expr::Expr {
    expr::Expr::field(THIS, name)
}

/// The pipeline the tracer starts from:
///
/// ```python
/// mt = mt.filter_cols(mt.pop == 'EUR')
/// mt = mt.filter_rows(mt.AF > min_af)
/// mt = mt.annotate_rows(cr = hl.agg.fraction(hl.is_defined(mt.GT)))
/// mt = mt.filter_rows(mt.cr > min_cr)
/// mt = mt.annotate_cols(dp = hl.agg.mean(mt.DP))
/// ```
pub fn tracer(min_af: f64, min_cr: f64) -> Vec<Method> {
    let float = |x| expr::Expr::Literal(HailType::Float64, x);
    let above = |name, x| expr::Expr::apply(">", [field(name), float(Value::Float64(x))]);
    let eur = expr::Expr::Literal(HailType::Str, Value::Str("EUR".into()));
    let count = |filter| Aggregation {
        aggregator: "count".into(),
        args: vec![],
        filter,
    };
    let called = count(Some(expr::Expr::apply("is_defined", [field("GT")])));
    // hl.agg.fraction in Hail 2, which counts and divides.
    let [n, matched] = [0, 1].map(|i| expr::Expr::Field(result(i)));
    let none = expr::Expr::Literal(HailType::Int64, Value::Int64(0));
    let fraction = Named {
        value: expr::Expr::if_else(
            expr::Expr::apply("==", [n.clone(), none]),
            float(Value::NA),
            expr::Expr::apply("/", [matched, n]),
        ),
        aggregations: vec![count(None), called],
    };
    vec![
        keep(Axis::Cols, expr::Expr::apply("==", [field("pop"), eur])),
        keep(Axis::Rows, above("AF", min_af)),
        annotate(Axis::Rows, "cr", fraction),
        keep(Axis::Rows, above("cr", min_cr)),
        annotate(
            Axis::Cols,
            "dp",
            Named::aggregate("mean", [field("DP")], None),
        ),
    ]
}

/// The matrix table a pipeline makes.
///
/// # Panics
///
/// If one of its methods returns an error.
pub fn run(methods: &[Method], dataset: &Dataset) -> MatrixTable {
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).expect("an accepted method");
    methods.iter().fold(matrix_table(dataset), call)
}
