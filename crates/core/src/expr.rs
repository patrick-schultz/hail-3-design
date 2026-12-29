//! Our own expression tree, its type checker and analyses, and its translation to DataFusion.
//!
//! An expression reads fields of the frames a statement takes as inputs, and says nothing about
//! where they are stored. Function bodies are in [`functions`](crate::functions).
//!
//! Not built yet: lambdas, `let`, array forms, and aggregation over an array.

mod text;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use arrow::array::{ArrayRef, RecordBatch, RecordBatchOptions};
use arrow::datatypes::{Field, Schema};
use datafusion_common::Column;
use datafusion_expr::{Expr as DfExpr, lit};
use datafusion_functions::core::expr_fn::{get_field, named_struct};

use crate::functions::{self, ScalarFunction, if_else, literal, resolve};
use crate::types::{HailType, Name, Value, from_arrow, to_arrow};

pub(crate) use text::{parse, parse_literal, write_literal};

/// A field of one of the inputs in scope, written `input.field`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FieldRef {
    pub input: Name,
    pub field: Name,
}

impl FieldRef {
    pub fn new(input: &str, field: &str) -> FieldRef {
        FieldRef {
            input: input.into(),
            field: field.into(),
        }
    }
}

impl fmt::Display for FieldRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.input, self.field)
    }
}

/// An expression as a front end writes it. [`check`] gives it types.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Literal(HailType, Value),
    Field(FieldRef),
    /// A function of the registry, by name.
    Apply(Name, Vec<Expr>),
    /// `NA` where the condition is. A branch that is not taken does not raise.
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    Struct(Vec<(Name, Expr)>),
    GetField(Box<Expr>, Name),
}

impl Expr {
    pub fn field(input: &str, field: &str) -> Expr {
        Expr::Field(FieldRef::new(input, field))
    }

    pub fn apply<const N: usize>(function: &str, args: [Expr; N]) -> Expr {
        Expr::Apply(function.into(), args.into())
    }

    pub fn if_else(condition: Expr, then: Expr, otherwise: Expr) -> Expr {
        Expr::If(condition.into(), then.into(), otherwise.into())
    }
}

impl Expr {
    /// The same expression with another in place of each field it reads.
    pub fn replace<E>(&self, value: &dyn Fn(&FieldRef) -> Result<Expr, E>) -> Result<Expr, E> {
        let all = |exprs: &[Expr]| -> Result<Vec<Expr>, E> {
            exprs.iter().map(|expr| expr.replace(value)).collect()
        };
        Ok(match self {
            Expr::Literal(ty, value) => Expr::Literal(ty.clone(), value.clone()),
            Expr::Field(field) => value(field)?,
            Expr::Apply(function, args) => Expr::Apply(function.clone(), all(args)?),
            Expr::If(condition, then, otherwise) => Expr::if_else(
                condition.replace(value)?,
                then.replace(value)?,
                otherwise.replace(value)?,
            ),
            Expr::Struct(fields) => {
                let values = fields
                    .iter()
                    .map(|(field, inner)| Ok((field.clone(), inner.replace(value)?)))
                    .collect::<Result<_, E>>()?;
                Expr::Struct(values)
            }
            Expr::GetField(base, field) => {
                Expr::GetField(base.replace(value)?.into(), field.clone())
            }
        })
    }
}

/// What the fields in scope are: the type of each, and the index variables it varies along.
///
/// Variables and not dimensions, because a statement can use one dimension under two variables.
#[derive(Clone, Debug, Default)]
pub struct Env(BTreeMap<FieldRef, (HailType, BTreeSet<Name>)>);

impl Env {
    pub fn bind(&mut self, field: FieldRef, ty: HailType, varies: BTreeSet<Name>) {
        self.0.insert(field, (ty, varies));
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TypeError {
    #[error("no field {0} is in scope")]
    UnknownField(FieldRef),
    #[error("no function {function}({}) exists", comma_separated(args))]
    NoSuchFunction { function: Name, args: Vec<HailType> },
    #[error("{value} is not a value of type {ty}")]
    BadLiteral { ty: HailType, value: String },
    #[error("a condition has to be a bool, not {0}")]
    BadCondition(HailType),
    #[error("the branches of a conditional have types {0} and {1}")]
    BranchesDiffer(HailType, HailType),
    #[error("{ty} has no field {field}")]
    NoSuchStructField { ty: HailType, field: Name },
    #[error("the field name {0} is used twice")]
    RepeatedField(Name),
}

fn comma_separated(types: &[HailType]) -> String {
    let names: Vec<String> = types.iter().map(ToString::to_string).collect();
    names.join(", ")
}

/// An expression with a type on every node, which only [`check`] makes.
#[derive(Clone, Debug)]
pub struct TypedExpr(Arc<Node>);

#[derive(Debug)]
struct Node {
    kind: TypedKind,
    ty: HailType,
    varies: BTreeSet<Name>,
}

/// The forms of [`Expr`], over typed expressions.
#[derive(Debug)]
pub enum TypedKind {
    Literal(Value),
    Field(FieldRef),
    Apply(&'static ScalarFunction, Vec<TypedExpr>),
    If(TypedExpr, TypedExpr, TypedExpr),
    Struct(Vec<TypedExpr>),
    GetField(TypedExpr, Name),
}

pub fn check(expr: &Expr, env: &Env) -> Result<TypedExpr, TypeError> {
    let all = |exprs: &[Expr]| -> Result<Vec<TypedExpr>, TypeError> {
        exprs.iter().map(|expr| check(expr, env)).collect()
    };
    let (kind, ty) = match expr {
        Expr::Literal(ty, value) => {
            if !value.has_type(ty) {
                return Err(TypeError::BadLiteral {
                    ty: ty.clone(),
                    value: value.to_string(),
                });
            }
            (TypedKind::Literal(value.clone()), ty.clone())
        }
        Expr::Field(field) => {
            let (ty, varies) = env
                .0
                .get(field)
                .ok_or_else(|| TypeError::UnknownField(field.clone()))?;
            return Ok(TypedExpr(Arc::new(Node {
                kind: TypedKind::Field(field.clone()),
                ty: ty.clone(),
                varies: varies.clone(),
            })));
        }
        Expr::Apply(name, args) => {
            let args = all(args)?;
            let types: Vec<HailType> = args.iter().map(|arg| arg.ty().clone()).collect();
            let (function, ty) =
                resolve(name, &types).ok_or_else(|| TypeError::NoSuchFunction {
                    function: name.clone(),
                    args: types,
                })?;
            (TypedKind::Apply(function, args), ty)
        }
        Expr::If(condition, then, otherwise) => {
            let condition = check(condition, env)?;
            let (then, otherwise) = (check(then, env)?, check(otherwise, env)?);
            if *condition.ty() != HailType::Bool {
                return Err(TypeError::BadCondition(condition.ty().clone()));
            }
            if then.ty() != otherwise.ty() {
                return Err(TypeError::BranchesDiffer(
                    then.ty().clone(),
                    otherwise.ty().clone(),
                ));
            }
            let ty = then.ty().clone();
            (TypedKind::If(condition, then, otherwise), ty)
        }
        Expr::Struct(fields) => {
            let mut types: Vec<(Name, HailType)> = Vec::new();
            let mut values = Vec::new();
            for (name, value) in fields {
                if types.iter().any(|(other, _)| other == name) {
                    return Err(TypeError::RepeatedField(name.clone()));
                }
                let value = check(value, env)?;
                types.push((name.clone(), value.ty().clone()));
                values.push(value);
            }
            (TypedKind::Struct(values), HailType::Struct(types))
        }
        Expr::GetField(base, name) => {
            let base = check(base, env)?;
            let found = match base.ty() {
                HailType::Struct(fields) => fields.iter().find(|(field, _)| field == name),
                _ => None,
            };
            let ty = match found {
                Some((_, ty)) => ty.clone(),
                None => {
                    return Err(TypeError::NoSuchStructField {
                        ty: base.ty().clone(),
                        field: name.clone(),
                    });
                }
            };
            (TypedKind::GetField(base, name.clone()), ty)
        }
    };
    let varies = kind
        .children()
        .flat_map(|child| child.0.varies.iter().cloned())
        .collect();
    Ok(TypedExpr(Arc::new(Node { kind, ty, varies })))
}

impl TypedKind {
    /// The expressions this one is made of.
    pub fn children(&self) -> impl Iterator<Item = &TypedExpr> {
        let children: Vec<&TypedExpr> = match self {
            TypedKind::Literal(_) | TypedKind::Field(_) => vec![],
            TypedKind::Apply(_, args) => args.iter().collect(),
            TypedKind::If(condition, then, otherwise) => vec![condition, then, otherwise],
            TypedKind::Struct(values) => values.iter().collect(),
            TypedKind::GetField(base, _) => vec![base],
        };
        children.into_iter()
    }
}

impl TypedExpr {
    pub fn kind(&self) -> &TypedKind {
        &self.0.kind
    }

    pub fn ty(&self) -> &HailType {
        &self.0.ty
    }

    /// The index variables the value varies along.
    pub fn varies(&self) -> &BTreeSet<Name> {
        &self.0.varies
    }

    /// The expression without its types, and with another name for each field it reads. This is how a
    /// pass moves an expression into a statement of its own, which checks it again.
    pub fn rename(&self, name: &dyn Fn(&FieldRef) -> FieldRef) -> Expr {
        let of = |expr: &TypedExpr| Box::new(expr.rename(name));
        match self.kind() {
            TypedKind::Literal(value) => Expr::Literal(self.ty().clone(), value.clone()),
            TypedKind::Field(field) => Expr::Field(name(field)),
            TypedKind::Apply(function, args) => {
                let args = args.iter().map(|arg| arg.rename(name)).collect();
                Expr::Apply(function.name.into(), args)
            }
            TypedKind::If(condition, then, otherwise) => {
                Expr::If(of(condition), of(then), of(otherwise))
            }
            TypedKind::Struct(values) => {
                let HailType::Struct(fields) = self.ty() else {
                    unreachable!("a struct expression has a struct type")
                };
                let fields = fields.iter().zip(values);
                Expr::Struct(
                    fields
                        .map(|((field, _), value)| (field.clone(), value.rename(name)))
                        .collect(),
                )
            }
            TypedKind::GetField(base, field) => Expr::GetField(of(base), field.clone()),
        }
    }

    pub fn fields_read(&self) -> BTreeSet<FieldRef> {
        match self.kind() {
            TypedKind::Field(field) => BTreeSet::from([field.clone()]),
            kind => kind.children().flat_map(TypedExpr::fields_read).collect(),
        }
    }

    /// The value where only some fields are known, if it is the same whatever the others are. It follows from
    /// what is declared about the functions, so `None` can also mean that nobody said. An error that the
    /// others would raise is not looked for.
    pub fn known(&self, field: &dyn Fn(&FieldRef) -> Option<Value>) -> Option<Value> {
        match self.kind() {
            TypedKind::Literal(value) => Some(value.clone()),
            TypedKind::Field(read) => field(read),
            TypedKind::Apply(function, args) => {
                let values: Vec<Option<Value>> = args.iter().map(|arg| arg.known(field)).collect();
                let mut strict = function.strict.iter().zip(&values);
                if strict.any(|(strict, value)| *strict && *value == Some(Value::NA)) {
                    return Some(Value::NA);
                }
                let mut annihilators = function.annihilators.iter();
                let is_there = |annihilator: &&functions::Annihilator| {
                    values[annihilator.argument].as_ref() == Some(&annihilator.value)
                };
                if let Some(annihilator) = annihilators.find(is_there) {
                    return Some(annihilator.result.clone());
                }
                let values: Vec<Value> = values.into_iter().collect::<Option<_>>()?;
                let types: Vec<HailType> = args.iter().map(|arg| arg.ty().clone()).collect();
                let literals = types.iter().zip(&values);
                let literals = literals.map(|(ty, value)| literal(ty, value)).collect();
                let applied = (function.build)(&types, literals);
                one_value(&applied, self.ty(), vec![], vec![]).ok()
            }
            TypedKind::If(condition, then, otherwise) => {
                let either = || Some((then.known(field)?, otherwise.known(field)?));
                match condition.known(field) {
                    Some(Value::Bool(true)) => then.known(field),
                    Some(Value::Bool(false)) => otherwise.known(field),
                    Some(_) => Some(Value::NA),
                    // It is `NA` if the condition is.
                    None if either() == Some((Value::NA, Value::NA)) => Some(Value::NA),
                    None => None,
                }
            }
            TypedKind::Struct(values) => {
                let values = values.iter().map(|value| value.known(field));
                Some(Value::Struct(values.collect::<Option<_>>()?))
            }
            TypedKind::GetField(base, name) => {
                let HailType::Struct(fields) = base.ty() else {
                    unreachable!("the type checker found a struct")
                };
                let place = fields.iter().position(|(field, _)| field == name)?;
                // The other fields of a struct that is made here need not be known.
                if let TypedKind::Struct(values) = base.kind() {
                    return values[place].known(field);
                }
                match base.known(field)? {
                    Value::Struct(values) => Some(values[place].clone()),
                    _ => Some(Value::NA),
                }
            }
        }
    }
}

impl fmt::Display for TypedExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write(f, &|f, field| write!(f, "{field}"))
    }
}

/// Translate to a DataFusion expression. `field` gives the expression each field is read as.
pub fn translate(expr: &TypedExpr, field: &dyn Fn(&FieldRef) -> DfExpr) -> DfExpr {
    match expr.kind() {
        TypedKind::Literal(value) => literal(expr.ty(), value),
        TypedKind::Field(read) => field(read),
        TypedKind::Apply(function, args) => {
            let types: Vec<HailType> = args.iter().map(|arg| arg.ty().clone()).collect();
            let args = args.iter().map(|arg| translate(arg, field)).collect();
            (function.build)(&types, args)
        }
        TypedKind::If(condition, then, otherwise) => {
            let condition = translate(condition, field);
            if_else(
                condition.clone().is_null(),
                literal(expr.ty(), &Value::NA),
                if_else(
                    condition,
                    translate(then, field),
                    translate(otherwise, field),
                ),
            )
        }
        TypedKind::Struct(values) => {
            let HailType::Struct(fields) = expr.ty() else {
                unreachable!("a struct expression has a struct type")
            };
            if fields.is_empty() {
                return literal(expr.ty(), &Value::Struct(vec![]));
            }
            let args = fields
                .iter()
                .zip(values)
                .flat_map(|((name, _), value)| [lit(name.as_ref()), translate(value, field)])
                .collect();
            named_struct(args)
        }
        TypedKind::GetField(base, name) => get_field(translate(base, field), name.as_ref()),
    }
}

/// An expression raised an error.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct EvalError(pub String);

/// The value of an expression for one value of each field it reads. This is what the expression
/// means: it translates with every field a column, and evaluates one row.
pub fn eval(expr: &TypedExpr, field: &dyn Fn(&FieldRef) -> Value) -> Result<Value, EvalError> {
    let mut types = BTreeMap::new();
    collect_types(expr, &mut types);
    let (mut fields, mut columns) = (Vec::new(), Vec::new());
    for (read, ty) in &types {
        fields.push(Field::new(read.to_string(), ty.arrow(), true));
        columns.push(to_arrow(ty, &[field(read)]));
    }
    // Not `col`, which would split the name at the dot.
    let translated = translate(expr, &|read| {
        DfExpr::Column(Column::from_name(read.to_string()))
    });
    one_value(&translated, expr.ty(), fields, columns)
}

/// What a DataFusion expression is on one row with these columns.
fn one_value(
    expr: &DfExpr,
    ty: &HailType,
    fields: Vec<Field>,
    columns: Vec<ArrayRef>,
) -> Result<Value, EvalError> {
    let raised = |error: &dyn fmt::Display| EvalError(error.to_string());
    let one_row = RecordBatchOptions::new().with_row_count(Some(1));
    let batch = RecordBatch::try_new_with_options(Schema::new(fields).into(), columns, &one_row)
        .map_err(|error| raised(&error))?;
    let array = functions::evaluate(expr, &batch).map_err(|error| raised(&error))?;
    Ok(from_arrow(ty, array.as_ref()).remove(0))
}

fn collect_types(expr: &TypedExpr, types: &mut BTreeMap<FieldRef, HailType>) {
    if let TypedKind::Field(field) = expr.kind() {
        types.insert(field.clone(), expr.ty().clone());
    }
    for child in expr.kind().children() {
        collect_types(child, types);
    }
}
