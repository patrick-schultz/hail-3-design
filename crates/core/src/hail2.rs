//! The Hail 2 layer: tables and matrix tables as Hail 2 defines them, each method emitting
//! unscheduled frames.
//!
//! A method that filters emits a Filter, and a gather of the entries through its index field.
//! `restrict` moves both to where they belong, so nothing here tries to emit few frames.
//!
//! An entry can be filtered in Hail 2, which is not the same as an entry whose fields are `NA`. That is
//! a field of the entries here, and a weight of every aggregation over them.
//!
//! Not built yet: globals; every method of [`BlockMatrix`] but `to_numpy`, and what makes one but
//! `genetic_relatedness_matrix`; `filter_entries`, and whatever else tells a user which entries are filtered;
//! most methods, also of [`Table`] and [`VariantDataset`]; aggregations inside
//! aggregations; conversions to `float32`; lookups in a table with repeated keys, and by a key that
//! varies with the entry; a looked-up row as one value.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::expr::{self, Env, FieldRef, TypeError};
use crate::frames::{
    Action, Body, Branch, Clause, Dimension, FieldType, Frame, FrameError, Input, Statement,
    Subscript, THIS, Term,
};
use crate::types::{HailType, Name, Value, call, unused_name};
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
    /// A field of the row of a table that has a key.
    Lookup {
        table: Frame,
        key: Vec<Expr>,
        field: Name,
    },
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

    /// What the field is called, if this is one, or a field of a struct.
    pub fn name(&self) -> Option<&Name> {
        match &self.0.kind {
            Kind::Field(_, name) | Kind::Lookup { field: name, .. } => Some(name),
            Kind::Of(expr::Expr::GetField(base, name), parts) => {
                let of_field = matches!(**base, expr::Expr::Field(_)) && parts[0].name().is_some();
                of_field.then_some(name)
            }
            Kind::Of(..) | Kind::Aggregation(_) => None,
        }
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
            Kind::Field(..) | Kind::Lookup { .. } => unreachable!("it does not aggregate"),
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
            Kind::Field(..) | Kind::Lookup { .. } => false,
            Kind::Aggregation(_) => true,
            Kind::Of(_, parts) => parts.iter().any(Expr::aggregates),
        }
    }

    /// Whether there is a lookup in it, outside an aggregation.
    fn looks_up(&self) -> bool {
        match &self.0.kind {
            Kind::Field(..) | Kind::Aggregation(_) => false,
            Kind::Lookup { .. } => true,
            Kind::Of(_, parts) => parts.iter().any(Expr::looks_up),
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
    /// The entry field that is true where the entry is not filtered, and `NA` or false where it is. They
    /// all exist if there is none. A user does not see it, and it makes way for a field of theirs.
    exists: Option<Name>,
}

/// What [`MatrixTable::exists`] is called, unless an entry field of the user has the name.
const EXISTS: &str = "exists";

/// Calls that are stored only where there is one, and reference data that is stored as runs along the
/// genome. A reader presents both as fields that are `NA` elsewhere, and a field that says where there is
/// something: [`PRESENT`] and [`COVERED`].
#[derive(Clone, Debug)]
pub struct VariantDataset {
    /// The first field of their key is the locus.
    rows: Frame,
    cols: Frame,
    /// Over the rows and the columns.
    calls: Frame,
    /// Over the genome and the columns.
    reference: Frame,
    col_key: Vec<Name>,
}

/// The field of the calls that is true where one is stored.
pub const PRESENT: &str = "present";
/// The field of the reference data that is true where a block covers the locus.
pub const COVERED: &str = "covered";
/// The role that the genome has in the reference data.
const GENOME: &str = "genome";

/// A frame over one dimension, sorted by its key if it has one.
#[derive(Clone, Debug)]
pub struct Table {
    rows: Frame,
}

/// A `float64` for each pair of places in two dimensions.
#[derive(Clone, Debug)]
pub struct BlockMatrix {
    /// Over the roles `row` and `col`.
    entries: Frame,
}

/// The field of a [`BlockMatrix`].
const CELL: &str = "x";

impl BlockMatrix {
    /// `to_numpy`
    pub fn collect(&self) -> Action {
        Action::Collect(self.entries.clone())
    }
}

/// A matrix table whose rows are put in groups, from [`MatrixTable::group_rows_by`].
#[derive(Clone, Debug)]
pub struct GroupedMatrixTable {
    mt: MatrixTable,
    /// One row for each group, which has its key.
    groups: Frame,
    /// The old rows, with an index field into the groups.
    members: Frame,
    /// What that index field is called.
    to_group: Name,
}

impl GroupedMatrixTable {
    /// `aggregate`: a row for each group, in the order of the key, with these entry fields. An
    /// aggregation is over the entries that a column has in the rows of a group.
    pub fn aggregate(&self, fields: &[(Name, Expr)]) -> Result<MatrixTable, Hail2Error> {
        let method = "aggregate";
        let mut found = Found::default();
        let outputs = self.mt.outputs(fields, &[Axis::Cols], method, &mut found)?;

        // A group and a column have an entry even if nothing is aggregated.
        let mut inputs = vec![input("G", &self.groups), input("C", &self.mt.cols)];
        if !found.aggregations.is_empty() {
            let to_group = Subscript::Through(FieldRef::new("M", &self.to_group));
            let to = [
                (ROW.into(), to_group),
                (COL.into(), Subscript::Var(COL.into())),
            ];
            let more = vec![input("M", &self.members)];
            let aggregated = self.mt.aggregated(&found, more, to.into(), &[])?;
            inputs.push(input(AGGREGATED, &aggregated));
        }
        inputs.extend(self.mt.looked_up(&found, &bodies(&outputs))?);
        let entries = compute(inputs, &[ROW, COL], outputs)?;
        let MatrixTable { cols, col_key, .. } = self.mt.clone();
        MatrixTable::new(self.groups.clone(), cols, entries, col_key)
    }
}

impl VariantDataset {
    /// Stored frames, over the roles `row`, `col` and `genome`.
    pub fn new(
        rows: Frame,
        cols: Frame,
        calls: Frame,
        reference: Frame,
        col_key: Vec<Name>,
    ) -> Result<VariantDataset, Hail2Error> {
        for (frame, flag) in [(&calls, PRESENT), (&reference, COVERED)] {
            if frame.field(flag) != Some(&FieldType::Value(HailType::Bool)) {
                return Err(Hail2Error::UnknownField(flag.into()));
            }
        }
        Ok(VariantDataset {
            rows,
            cols,
            calls,
            reference,
            col_key,
        })
    }

    /// `hl.vds.to_dense_mt`: an entry for each row and column, which is the call if one is stored, even
    /// if its fields are `NA`, and otherwise the reference block that covers the locus. If there is
    /// neither, the entry is filtered.
    pub fn to_dense_mt(&self) -> Result<MatrixTable, Hail2Error> {
        let genome = &self.reference.roles()[GENOME];
        let locus = self.rows.key_names().first().cloned();
        let locus = locus.ok_or_else(|| FrameError::NoKey(self.rows.to_string()))?;
        let at_locus = unused(&self.rows, "at_locus");
        let located = self
            .rows
            .lookup(&[locus], &Frame::points(genome)?, &at_locus)?;

        let is_shown = |flag: &'static str| move |name: &&Name| ***name != *flag;
        let names = self.calls.fields().map(|(name, _)| name);
        let names: Vec<&Name> = names.filter(is_shown(PRESENT)).collect();
        let first = |value, flag| {
            Body::Term(Term {
                args: vec![value],
                weight: Some(flag),
            })
        };
        let yes = || expr::Expr::Literal(HailType::Bool, Value::Bool(true));
        let present = || expr::Expr::field("V", PRESENT);
        let covered = || expr::Expr::field("B", COVERED);
        let called = names
            .iter()
            .map(|name| first(expr::Expr::field("V", name), present()));
        let block = names
            .iter()
            .map(|name| first(self.of_block(name), covered()));

        let mut reference = input("B", &self.reference);
        let through = Subscript::Through(FieldRef::new("R", &at_locus));
        reference.at.insert(GENOME.into(), through);
        let to = || [ROW, COL].map(|role| (role.into(), variable(role))).into();
        let branches = vec![
            branch(
                vec![input("V", &self.calls)],
                to(),
                &[],
                called.chain([first(yes(), present())]).collect(),
            ),
            branch(
                vec![input("R", &located), reference],
                to(),
                &[],
                block.chain([first(yes(), covered())]).collect(),
            ),
        ];
        let exists = unused_name(&names, EXISTS);
        let outputs = names.iter().map(|name| (*name).clone());
        let outputs = outputs.chain([exists.clone()]);
        let entries = Frame::index(Statement {
            branches,
            outputs: outputs.map(|name| (name, Some("first".into()))).collect(),
        })?;
        let mt = MatrixTable {
            rows: self.rows.clone(),
            cols: self.cols.clone(),
            entries,
            col_key: self.col_key.clone(),
            exists: Some(exists),
        };
        mt.check()?;
        Ok(mt)
    }

    /// What a field of the calls is where there is only a reference block: the field it has of that name,
    /// or `NA`. The genotype is `0/0` if it has none.
    fn of_block(&self, name: &Name) -> expr::Expr {
        const GENOTYPES: [&str; 2] = ["GT", "LGT"];
        let has = |name: &&str| self.reference.field(name).is_some();
        let has_gt = self.calls.field("GT").is_some();
        let is_genotype = **name == *GENOTYPES[usize::from(!has_gt)];
        if has(&&**name) {
            return expr::Expr::field("B", name);
        }
        if is_genotype {
            return match GENOTYPES.iter().find(|name| has(name)) {
                Some(other) => expr::Expr::field("B", other),
                None => expr::Expr::Literal(HailType::Call, Value::Call(hom_ref())),
            };
        }
        let Some(FieldType::Value(ty)) = self.calls.field(name) else {
            unreachable!("a stored field has values")
        };
        expr::Expr::Literal(ty.clone(), Value::NA)
    }
}

/// `hl.call(0, 0)`: diploid and not phased.
fn hom_ref() -> i32 {
    call::pack(&[0, 0], false).expect("it is small")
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
            exists: None,
        };
        mt.check()?;
        Ok(mt)
    }

    /// Whether every field that a user sees has a name of its own, and every column key is a field.
    fn check(&self) -> Result<(), Hail2Error> {
        let mut known = BTreeSet::new();
        for axis in [Axis::Rows, Axis::Cols, Axis::Entries] {
            for (name, _) in self.frame(axis).fields() {
                if !self.is_hidden(axis, name) && !known.insert(name) {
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
            Some(FieldType::Value(ty)) if !self.is_hidden(*axis, name) => {
                let field = Kind::Field(self.frame(*axis).clone(), name.into());
                Some(Expr::new(field, ty.clone()))
            }
            _ => None,
        };
        let found = EVERY_AXIS.iter().find_map(find);
        found.ok_or_else(|| Hail2Error::UnknownField(name.into()))
    }

    /// The fields that the rows are sorted by.
    pub fn row_key(&self) -> &[Name] {
        self.rows.key_names()
    }

    pub fn col_key(&self) -> &[Name] {
        &self.col_key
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
        let mut mt = self.clone();
        mt.col_key = key.to_vec();
        mt.check()?;
        Ok(mt)
    }

    /// Put rows with equal values of these fields in a group. `NA` is a value like any other, and its
    /// group is the last.
    pub fn group_rows_by(&self, key: &[(Name, Expr)]) -> Result<GroupedMatrixTable, Hail2Error> {
        let keyed = self.computed(Axis::Rows, key, "group_rows_by", false)?;
        let names: Vec<Name> = key.iter().map(|(name, _)| name.clone()).collect();
        let to_group = unused(&keyed, "to_group");
        let (groups, members) = match keyed.group(&names, &to_group) {
            Err(FrameError::NotSortable(..)) => {
                let key = "group_rows_by a key that is not of bools, integers or strings";
                return Err(Hail2Error::NotBuilt(key));
            }
            grouped => grouped?,
        };
        Ok(GroupedMatrixTable {
            mt: self.clone(),
            groups,
            members,
            to_group,
        })
    }

    /// `hl.genetic_relatedness_matrix`: for each two columns, the sum over the rows of the product of their
    /// standardized numbers of alternate alleles, over half of the number of rows. Rows where all calls
    /// have the same number of alleles, 0 or all, are left out.
    pub fn genetic_relatedness_matrix(&self, call: &Expr) -> Result<BlockMatrix, Hail2Error> {
        let method = "genetic_relatedness_matrix";
        let [gt, sum, called, mean, sd, z] =
            ["gt", "sum", "called", "mean", "sd", "z"].map(|name| self.unused(name));
        let apply = |function, args: &[&Expr]| {
            Expr::apply(function, args.iter().copied().cloned().collect())
        };
        let float = |value| Expr::literal(HailType::Float64, Value::Float64(value));
        let int = |value| Expr::literal(HailType::Int64, Value::Int64(value));

        // The value of an entry that is filtered is `NA` here.
        let mut alleles = apply("n_alt_alleles", &[call])?;
        if let Some(exists) = &self.exists {
            let exists = Kind::Field(self.entries.clone(), exists.clone());
            let missing = Expr::literal(alleles.ty().clone(), Value::NA)?;
            alleles = Expr::if_else(Expr::new(exists, HailType::Bool), alleles, missing)?;
        }
        let mt = self.annotate(Axis::Entries, &[(gt.clone(), alleles)], method)?;

        let alleles = mt.field(&gt)?;
        let is_called = apply("is_defined", &[&alleles])?;
        let sums = [
            (sum.clone(), Expr::aggregate("sum", vec![alleles])?),
            (
                called.clone(),
                Expr::aggregate("count", vec![])?.filter(&is_called)?,
            ),
        ];
        let mt = mt.annotate(Axis::Rows, &sums, method)?;

        let (total, number) = (mt.field(&sum)?, mt.field(&called)?);
        let some = apply(">", &[&total, &int(0)?])?;
        let not_all = apply("<", &[&total, &apply("*", &[&int(2)?, &number])?])?;
        let varies = apply("&", &[&some, &not_all])?;
        let mt = mt.filter(Axis::Rows, &varies, true, method)?;

        let of_row = apply("/", &[&mt.field(&sum)?, &mt.field(&called)?])?;
        let mt = mt.annotate(Axis::Rows, &[(mean.clone(), of_row)], method)?;
        let of_row = mt.field(&mean)?;
        let variance = apply("*", &[&of_row, &apply("-", &[&float(2.0)?, &of_row])?])?;
        let deviation = (sd.clone(), apply("sqrt", &[&variance])?);
        let mt = mt.annotate(Axis::Rows, &[deviation], method)?;

        let centered = apply("-", &[&mt.field(&gt)?, &mt.field(&mean)?])?;
        let standardized = apply("/", &[&centered, &mt.field(&sd)?])?;
        let standardized = apply("coalesce", &[&standardized, &float(0.0)?])?;
        let mt = mt.annotate(Axis::Entries, &[(z.clone(), standardized)], method)?;

        let products = mt.products_of_cols(&z)?;
        let number = vec![(called.clone(), Some("count".into()), term([]))];
        let number = write(vec![mt.read(Axis::Rows)], BTreeMap::new(), &[ROW], number)?;
        let half = expr::Expr::apply("to_float64", [expr::Expr::field("N", &called)]);
        let two = expr::Expr::Literal(HailType::Float64, Value::Float64(2.0));
        let half = expr::Expr::apply("/", [half, two]);
        let scaled = expr::Expr::apply("/", [expr::Expr::field("K", &z), half]);
        let inputs = vec![input("K", &products), input("N", &number)];
        let entries = compute(
            inputs,
            &[ROW, COL],
            vec![(CELL.into(), None, term([scaled]))],
        )?;
        Ok(BlockMatrix { entries })
    }

    /// The sum over the rows of the products of an entry field at every two columns.
    fn products_of_cols(&self, field: &Name) -> Result<Frame, FrameError> {
        const OTHER: &str = "other";
        let at = |name: &str, col: &str| {
            let at = [(ROW.into(), variable(ROW)), (COL.into(), variable(col))];
            let frame = self.entries.clone();
            let name = name.into();
            Input {
                name,
                frame,
                at: at.into(),
            }
        };
        let roles = self.entries.roles();
        let over = |var: &str, role: &str| (var.into(), roles[role].clone());
        let args = ["X", "Y"].map(|input| expr::Expr::field(input, field));
        Frame::index(Statement {
            branches: vec![Branch {
                vars: vec![over(ROW, ROW), over(COL, COL), over(OTHER, COL)],
                inputs: vec![at("X", COL), at("Y", OTHER)],
                clauses: vec![(ROW.into(), Clause::Reduce)],
                values: vec![term(args)],
                to: [(ROW.into(), variable(COL)), (COL.into(), variable(OTHER))].into(),
            }],
            outputs: vec![(field.clone(), Some("dot".into()))],
        })
    }

    /// A name that no field has.
    fn unused(&self, name: &str) -> Name {
        let taken = EVERY_AXIS
            .iter()
            .flat_map(|&axis| self.frame(axis).fields());
        let taken: Vec<&Name> = taken.map(|(name, _)| name).collect();
        unused_name(&taken, name)
    }

    /// Whether this is the field that says which entries exist.
    fn is_hidden(&self, axis: Axis, name: &str) -> bool {
        axis == Axis::Entries && self.exists.as_deref() == Some(name)
    }

    /// What the field that says which entries exist is called once the entries have these fields too.
    fn exists_beside(&self, fields: &[(Name, Expr)]) -> Option<Name> {
        let exists = self.exists.as_ref()?;
        if fields.iter().all(|(name, _)| name != exists) {
            return Some(exists.clone());
        }
        let old = self.entries.fields().map(|(name, _)| name);
        let taken: Vec<&Name> = old.chain(fields.iter().map(|(name, _)| name)).collect();
        Some(unused_name(&taken, EXISTS))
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
            Axis::Rows => self.row_key().contains(name),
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
        let mut mt = self.with(axis, self.annotated(axis, fields, method)?);
        if axis == Axis::Entries {
            mt.exists = self.exists_beside(fields);
        }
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
        // A condition that needs other frames is a field for as long as it takes to filter.
        let (of, keep) = if !keep.aggregates() && !keep.looks_up() {
            let keep = self.located(keep, &[axis], method, &mut Found::default())?;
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
        let filtered = of.filter(&keep, &up)?;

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
        self.computed(axis, fields, method, true)
    }

    /// Fields of an axis, in a frame that also has those there are if it `keeps` them.
    fn computed(
        &self,
        axis: Axis,
        fields: &[(Name, Expr)],
        method: &'static str,
        keeps: bool,
    ) -> Result<Frame, Hail2Error> {
        let (scope, to): (&[Axis], &[&str]) = match axis {
            Axis::Rows => (&[Axis::Rows], &[ROW]),
            Axis::Cols => (&[Axis::Cols], &[COL]),
            Axis::Entries => (&EVERY_AXIS, &[ROW, COL]),
        };
        let mut found = Found::default();
        let mut new = self.outputs(fields, scope, method, &mut found)?;

        let mut inputs: Vec<Input> = scope.iter().map(|axis| self.read(*axis)).collect();
        if !found.aggregations.is_empty() {
            let reduced = match axis {
                Axis::Rows => COL,
                Axis::Cols => ROW,
                Axis::Entries => return Err(Hail2Error::CannotAggregate(method)),
            };
            let at = to.iter().map(|&role| (role.into(), variable(role)));
            let aggregated = self.aggregated(&found, vec![], at.collect(), &[reduced])?;
            inputs.push(input(AGGREGATED, &aggregated));
        }
        inputs.extend(self.looked_up(&found, &bodies(&new))?);

        let mut outputs = Vec::new();
        for (name, _) in self.frame(axis).fields().filter(|_| keeps) {
            if self.is_hidden(axis, name) {
                let (_, aggregator, value) = copy(axis.input(), name);
                let name = self.exists_beside(fields).expect("it is there");
                outputs.push((name, aggregator, value));
                continue;
            }
            let replaced = new.iter().position(|(other, ..)| other == name);
            outputs.push(match replaced {
                Some(i) => new.remove(i),
                None => copy(axis.input(), name),
            });
        }
        outputs.extend(new);
        Ok(compute(inputs, to, outputs)?)
    }

    fn read(&self, axis: Axis) -> Input {
        input(axis.input(), self.frame(axis))
    }

    /// New fields as outputs of a statement that can read the frames of `scope`.
    fn outputs(
        &self,
        fields: &[(Name, Expr)],
        scope: &[Axis],
        method: &'static str,
        found: &mut Found,
    ) -> Result<Vec<Output>, Hail2Error> {
        let mut outputs: Vec<Output> = Vec::new();
        for (name, value) in fields {
            if outputs.iter().any(|(other, ..)| other == name) {
                return Err(FrameError::RepeatedName(name.clone()).into());
            }
            let value = self.located(value, scope, method, found)?;
            outputs.push((name.clone(), None, term([value])));
        }
        Ok(outputs)
    }

    /// The results of the aggregations, each a field called as [`result`] says.
    fn aggregated(
        &self,
        found: &Found,
        more: Vec<Input>,
        to: BTreeMap<Name, Subscript>,
        reduced: &[&str],
    ) -> Result<Frame, Hail2Error> {
        let exists = || {
            let exists = self.exists.as_ref()?;
            Some(expr::Expr::field(Axis::Entries.input(), exists))
        };
        let outputs = found.aggregations.iter().enumerate();
        let outputs = outputs.map(|(i, aggregation)| {
            let weight = match (exists(), aggregation.filter.clone()) {
                (Some(exists), Some(filter)) => Some(expr::Expr::apply("&", [exists, filter])),
                (exists, filter) => exists.or(filter),
            };
            let body = Body::Term(Term {
                args: aggregation.args.clone(),
                weight,
            });
            (result(i).field, Some(aggregation.aggregator.clone()), body)
        });
        let outputs: Vec<Output> = outputs.collect();
        let mut inputs: Vec<Input> = EVERY_AXIS.iter().map(|axis| self.read(*axis)).collect();
        inputs.extend(more);
        inputs.extend(self.looked_up(found, &bodies(&outputs))?);
        Ok(write(inputs, to, reduced, outputs)?)
    }

    /// The inputs that a statement needs for the lookups that these expressions read.
    fn looked_up(&self, found: &Found, reads: &[&expr::Expr]) -> Result<Vec<Input>, Hail2Error> {
        let mut inputs = Vec::new();
        for (i, lookup) in found.lookups.iter().enumerate() {
            let table = Name::from(format!("T{i}"));
            let is_used = |expr: &&expr::Expr| fields_of(expr).any(|field| field.input == table);
            if !reads.iter().any(is_used) {
                continue;
            }
            let role = if lookup.of == Axis::Rows { ROW } else { COL };
            let frame = self.frame(lookup.of);
            let plain = lookup.key.iter().map(|value| match value {
                expr::Expr::Field(field) => Some(field.field.clone()),
                _ => None,
            });
            let (of, key) = if let Some(names) = plain.collect::<Option<Vec<Name>>>() {
                (frame.clone(), names)
            } else {
                let names = (0..lookup.key.len()).map(|i| Name::from(format!("k{i}")));
                let names: Vec<Name> = names.collect();
                let values = names.iter().zip(&lookup.key);
                let values = values.map(|(name, key)| (name.clone(), None, term([key.clone()])));
                let of = compute(vec![self.read(lookup.of)], &[role], values.collect())?;
                (of, names)
            };
            let index = unused(&of, "at");
            let asking = Name::from(format!("L{i}"));
            inputs.push(input(&asking, &of.lookup(&key, &lookup.table, &index)?));
            let (role, _) = lookup.table.only_role()?;
            inputs.push(Input {
                name: table,
                frame: lookup.table.clone(),
                at: [(
                    role.clone(),
                    Subscript::Through(FieldRef::new(&asking, &index)),
                )]
                .into(),
            });
        }
        Ok(inputs)
    }

    /// An expression as a statement of this matrix table reads it, outside an aggregation from the
    /// frames of `scope` only. The aggregations and lookups in it are added to those that were found,
    /// unless they are there already.
    fn located(
        &self,
        expr: &Expr,
        scope: &[Axis],
        method: &'static str,
        found: &mut Found,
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
                // There is no aggregation in its arguments, so none is added while it is located.
                let mut every = |expr: &Expr| self.located(expr, &EVERY_AXIS, method, found);
                let args = aggregation.args.iter().map(&mut every);
                let args = args.collect::<Result<_, _>>()?;
                let aggregation = Aggregation {
                    aggregator: aggregation.aggregator.clone(),
                    args,
                    filter: aggregation.filter.as_ref().map(every).transpose()?,
                };
                Ok(expr::Expr::Field(result(place(
                    &mut found.aggregations,
                    aggregation,
                ))))
            }
            Kind::Lookup { table, key, field } => {
                // Nor is there a lookup in a key.
                let key = key
                    .iter()
                    .map(|value| self.located(value, scope, method, found));
                let key = key.collect::<Result<Vec<_>, _>>()?;
                let of = |axis: &Axis| {
                    let mut fields = key.iter().flat_map(fields_of).peekable();
                    fields.peek().is_some() && fields.all(|field| *field.input == *axis.input())
                };
                let Some(&of) = [Axis::Rows, Axis::Cols].iter().find(|axis| of(axis)) else {
                    let form = "a lookup by a key that is not of the row fields or of the column \
                                fields alone";
                    return Err(Hail2Error::NotBuilt(form));
                };
                let table = table.clone();
                let i = place(&mut found.lookups, Lookup { of, key, table });
                Ok(expr::Expr::field(&format!("T{i}"), field))
            }
            Kind::Of(value, parts) => {
                let parts = parts
                    .iter()
                    .map(|expr| self.located(expr, scope, method, found))
                    .collect::<Result<Vec<_>, _>>()?;
                value.replace(&|field| {
                    let i = (0..parts.len()).find(|i| part(*i) == *field);
                    Ok(parts[i.expect("it is well typed")].clone())
                })
            }
        }
    }
}

/// What is in the expressions of a statement, each once.
#[derive(Default)]
struct Found {
    aggregations: Vec<Aggregation<expr::Expr>>,
    /// A statement reads the table of lookup `i` as the input `Ti`.
    lookups: Vec<Lookup>,
}

/// The row of a table for each row or each column.
#[derive(PartialEq)]
struct Lookup {
    of: Axis,
    key: Vec<expr::Expr>,
    table: Frame,
}

/// Where an item is in a list, which it is added to if it is not there.
fn place<T: PartialEq>(items: &mut Vec<T>, item: T) -> usize {
    let known = items.iter().position(|other| *other == item);
    known.unwrap_or_else(|| {
        items.push(item);
        items.len() - 1
    })
}

fn fields_of(expr: &expr::Expr) -> impl Iterator<Item = FieldRef> + use<> {
    let fields = Cell::new(Vec::new());
    let read = |field: &FieldRef| {
        let mut read = fields.take();
        read.push(field.clone());
        fields.set(read);
        Ok::<_, std::convert::Infallible>(expr::Expr::Field(field.clone()))
    };
    let Ok(_) = expr.replace(&read);
    fields.into_inner().into_iter()
}

/// The expressions of some outputs.
fn bodies(outputs: &[Output]) -> Vec<&expr::Expr> {
    let terms = outputs.iter().filter_map(|(_, _, body)| match body {
        Body::Term(term) => Some(term.args.iter().chain(&term.weight)),
        Body::Index(_) => None,
    });
    terms.flatten().collect()
}

/// `table[key]`: the row of a table for each row or each column.
#[derive(Clone, Debug)]
pub struct Row {
    /// Whether there is one. A field of a row that is there can be `NA` too.
    pub is_defined: Expr,
    /// Its fields, without those of the key of the table.
    pub fields: Vec<(Name, Expr)>,
}

impl Table {
    /// A table of a stored frame.
    pub fn new(rows: Frame) -> Table {
        Table { rows }
    }

    /// `table[key]`
    pub fn index(&self, key: &[Expr]) -> Result<Row, Hail2Error> {
        let key_names = self.rows.key_names();
        let Some(first) = key_names.first() else {
            return Err(FrameError::NoKey(self.rows.to_string()).into());
        };
        // A key that is `NA` finds nothing, so no field of the key of a row that is found is `NA`.
        let first = self.lookup(key.to_vec(), first)?;
        let fields = self.rows.fields().map(|(name, _)| name);
        let fields = fields.filter(|name| !key_names.contains(name));
        let fields = fields.map(|name| Ok((name.clone(), self.lookup(key.to_vec(), name)?)));
        Ok(Row {
            is_defined: Expr::apply("is_defined", vec![first])?,
            fields: fields.collect::<Result<_, Hail2Error>>()?,
        })
    }

    /// `table[key].field`, which is `NA` where no row has the key, or part of the key is `NA`.
    pub fn lookup(&self, key: Vec<Expr>, field: &str) -> Result<Expr, Hail2Error> {
        if key.iter().any(|key| key.aggregates() || key.looks_up()) {
            let form = "a lookup by the result of an aggregation or of another lookup";
            return Err(Hail2Error::NotBuilt(form));
        }
        let types = match self.rows.unique_key() {
            Err(FrameError::RepeatedKey(_)) => {
                return Err(Hail2Error::NotBuilt(
                    "a lookup in a table that repeats keys",
                ));
            }
            Err(FrameError::NotSortable(..)) => {
                let form = "a lookup by a key that is not of bools, integers or strings";
                return Err(Hail2Error::NotBuilt(form));
            }
            types => types?.into_iter().map(|(_, ty)| ty),
        };
        let types: Vec<HailType> = types.collect();
        let found: Vec<HailType> = key.iter().map(|key| key.ty().clone()).collect();
        if types != found {
            return Err(FrameError::WrongKey { key: types, found }.into());
        }
        let Some(FieldType::Value(ty)) = self.rows.field(field) else {
            return Err(Hail2Error::UnknownField(field.into()));
        };
        let kind = Kind::Lookup {
            table: self.rows.clone(),
            key,
            field: field.into(),
        };
        Ok(Expr::new(kind, ty.clone()))
    }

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
        at: roles.map(|role| (role.clone(), variable(role))).collect(),
    }
}

/// A variable is called by the role it is for.
fn variable(role: &str) -> Subscript {
    Subscript::Var(role.into())
}

/// The frame over the roles `to` that a statement computes, with a value at each place.
fn compute(inputs: Vec<Input>, to: &[&str], outputs: Vec<Output>) -> Result<Frame, FrameError> {
    let to = to.iter().map(|&role| (role.into(), variable(role)));
    write(inputs, to.collect(), &[], outputs)
}

/// The frame that a statement computes over its variables for rows and columns, some of them reduced.
fn write(
    inputs: Vec<Input>,
    to: BTreeMap<Name, Subscript>,
    reduced: &[&str],
    outputs: Vec<Output>,
) -> Result<Frame, FrameError> {
    let (values, outputs) = outputs
        .into_iter()
        .map(|(name, aggregator, body)| (body, (name, aggregator)))
        .unzip();
    Frame::index(Statement {
        branches: vec![branch(inputs, to, reduced, values)],
        outputs,
    })
}

fn branch(
    inputs: Vec<Input>,
    to: BTreeMap<Name, Subscript>,
    reduced: &[&str],
    values: Vec<Body<expr::Expr>>,
) -> Branch<expr::Expr> {
    let over = |role: &str| {
        let mut read = inputs
            .iter()
            .filter(|input| input.at.get(role) == Some(&variable(role)));
        Some((Name::from(role), read.next()?.frame.roles()[role].clone()))
    };
    let vars: Vec<(Name, Dimension)> = [ROW, COL].into_iter().filter_map(over).collect();
    let clauses = reduced.iter().map(|&var| (var.into(), Clause::Reduce));
    Branch {
        vars,
        clauses: clauses.collect(),
        inputs,
        values,
        to,
    }
}

/// A name that no field of the frame has.
fn unused(frame: &Frame, name: &str) -> Name {
    let taken: Vec<&Name> = frame.fields().map(|(name, _)| name).collect();
    unused_name(&taken, name)
}
