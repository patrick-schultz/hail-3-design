//! A reference model of Hail 2's matrix tables, the methods as values, and generated pipelines.
//!
//! The model is a list of rows, a list of columns and a grid of entries, some of which can be filtered,
//! and each method is a loop over them. It shares expressions and aggregators with the frames, and nothing else.

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::exprs::{self, Shape};
use super::frames::{Dataset, sort_key};
use super::{Choices, values};
use crate::aggregators::{self, Groups};
use crate::expr::{self, Env, FieldRef, TypedExpr, check, eval};
use crate::frames::{FieldType, Frame, SourceId, THIS};
use crate::hail2::{
    Aggregation, Axis, COVERED, Expr, Hail2Error, MatrixTable, PRESENT, Table, VariantDataset, part,
};
use crate::model::{ModelField, ModelFrame};
use crate::types::{HailType, Name, Value, from_arrow, to_arrow};

/// A Hail 2 expression that knows its fields by name, as [`THIS`], so that it can be over any matrix
/// table that has them. It reads the results of its aggregations as [`result`] says, and those of its
/// lookups as [`looked_up`] does. An aggregation can read the second too.
#[derive(Clone, Debug)]
pub struct Named {
    value: expr::Expr,
    aggregations: Vec<Aggregation<expr::Expr>>,
    lookups: Vec<Lookup>,
}

/// `table[key].field`
#[derive(Clone, Debug)]
struct Lookup {
    table: Table,
    /// Which one it is of the dataset's.
    place: usize,
    key: Vec<expr::Expr>,
    field: Name,
}

const TABLE: &str = "table";

fn looked_up(i: usize) -> FieldRef {
    FieldRef::new(TABLE, &format!("t{i}"))
}

fn result(i: usize) -> FieldRef {
    FieldRef::new("agg", &i.to_string())
}

impl From<expr::Expr> for Named {
    fn from(value: expr::Expr) -> Named {
        Named {
            value,
            aggregations: vec![],
            lookups: vec![],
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
            lookups: vec![],
        }
    }

    /// `table[key].field`, where the table is that of the dataset
    pub fn lookup(table: Table, key: expr::Expr, field: &str) -> Named {
        Named::found(table, 0, vec![key], field)
    }

    /// `sites[key].field`, where the table is that of the dataset
    pub fn site(sites: Table, key: Vec<expr::Expr>, field: &str) -> Named {
        Named::found(sites, 1, key, field)
    }

    fn found(table: Table, place: usize, key: Vec<expr::Expr>, field: &str) -> Named {
        Named {
            value: expr::Expr::Field(looked_up(0)),
            aggregations: vec![],
            lookups: vec![Lookup {
                table,
                place,
                key,
                field: field.into(),
            }],
        }
    }

    /// The same, with its lookups in other tables that have the fields.
    fn in_tables(&self, tables: &[Table; 2]) -> Named {
        let mut named = self.clone();
        for lookup in &mut named.lookups {
            lookup.table = tables[lookup.place].clone();
        }
        named
    }

    /// # Errors
    ///
    /// If the matrix table does not have a field, or it has another type.
    pub fn of(&self, mt: &MatrixTable) -> Result<Expr, Hail2Error> {
        let lookups = self.lookups.iter().map(|lookup| {
            let key = lookup.key.iter().map(|key| over(mt, key, &[], &[]));
            let key = key.collect::<Result<_, _>>()?;
            lookup.table.lookup(key, &lookup.field)
        });
        let lookups = lookups.collect::<Result<Vec<_>, _>>()?;
        let aggregated = self.aggregations.iter().map(|aggregation| {
            let value = |expr: &expr::Expr| over(mt, expr, &[], &lookups);
            let args = aggregation.args.iter().map(value).collect::<Result<_, _>>();
            let aggregated = Expr::aggregate(&aggregation.aggregator, args?)?;
            match &aggregation.filter {
                Some(filter) => aggregated.filter(&value(filter)?),
                None => Ok(aggregated),
            }
        });
        let aggregated = aggregated.collect::<Result<Vec<_>, _>>()?;
        over(mt, &self.value, &aggregated, &lookups)
    }
}

fn over(
    mt: &MatrixTable,
    value: &expr::Expr,
    results: &[Expr],
    lookups: &[Expr],
) -> Result<Expr, Hail2Error> {
    let parts = RefCell::new(Vec::new());
    let value = value.replace(&|field| {
        let result = (0..results.len()).find(|i| result(*i) == *field);
        let lookup = (0..lookups.len()).find(|i| looked_up(*i) == *field);
        let expr = match (result, lookup) {
            (Some(i), _) => results[i].clone(),
            (_, Some(i)) => lookups[i].clone(),
            _ => mt.field(&field.field)?,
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
    /// `group_rows_by(key).aggregate(entries)`
    GroupRows(Vec<(Name, Named)>, Vec<(Name, Named)>),
}

impl Method {
    /// The same, with its lookups in other tables that have the fields: the table and the sites. A
    /// generated method looks up in the dataset's, and one that is run needs them stored.
    #[must_use]
    pub fn in_tables(&self, tables: &[Table; 2]) -> Method {
        let of = |fields: &[(Name, Named)]| {
            let fields = fields.iter();
            fields
                .map(|(name, value)| (name.clone(), value.in_tables(tables)))
                .collect()
        };
        match self {
            Method::Annotate(axis, fields) => Method::Annotate(*axis, of(fields)),
            Method::Filter(axis, keep, matches) => {
                Method::Filter(*axis, keep.in_tables(tables), *matches)
            }
            Method::KeyColsBy(key) => Method::KeyColsBy(key.clone()),
            Method::GroupRows(key, entries) => Method::GroupRows(of(key), of(entries)),
        }
    }

    /// # Errors
    ///
    /// If the pipeline is not one that Hail 2 accepts, or it is not built yet.
    pub fn call(&self, mt: &MatrixTable) -> Result<MatrixTable, Hail2Error> {
        let of = |fields: &[(Name, Named)]| {
            let fields = fields.iter();
            let fields = fields.map(|(name, value)| Ok((name.clone(), value.of(mt)?)));
            fields.collect::<Result<Vec<_>, Hail2Error>>()
        };
        match self {
            Method::Annotate(axis, fields) => {
                let fields = of(fields)?;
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
            Method::GroupRows(key, entries) => {
                mt.group_rows_by(&of(key)?)?.aggregate(&of(entries)?)
            }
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

/// The dataset as a variant dataset, with no column key.
///
/// # Panics
///
/// If its frames are not those of one.
pub fn variant_dataset(dataset: &Dataset, calls: &Frame, reference: &Frame) -> VariantDataset {
    let [rows, cols] = [&dataset.rows, &dataset.cols].map(Frame::clone);
    VariantDataset::new(rows, cols, calls.clone(), reference.clone(), vec![])
        .expect("four frames that share their dimensions")
}

type Fields = BTreeMap<Name, Value>;

/// What a matrix table holds.
#[derive(Clone, Debug)]
pub struct Reference {
    types: [Vec<(Name, HailType)>; 3],
    rows: Vec<Fields>,
    cols: Vec<Fields>,
    /// By row and then by column. One that is filtered has `NA` for every field, and nothing reads it.
    entries: Vec<Vec<Fields>>,
    exists: Vec<Vec<bool>>,
    row_key: Vec<Name>,
    col_key: Vec<Name>,
    /// The tables that are looked up in, which no method changes.
    tables: [Stored; 2],
}

#[derive(Clone, Debug)]
struct Stored {
    table: Table,
    types: Vec<(Name, HailType)>,
    key: Vec<Name>,
    rows: Vec<Fields>,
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
        let stored = |name: &str, frame: &Frame| {
            let table = dataset.read(&source, &Name::from(name));
            Stored {
                table: Table::new(frame.clone()),
                types: types(frame),
                key: frame.key_names().to_vec(),
                rows: (0..table.extents["row"]).map(|t| cell(&table, t)).collect(),
            }
        };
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
            exists: vec![vec![true; n_cols]; n_rows],
            row_key: dataset.rows.key_names().to_vec(),
            col_key: vec![],
            tables: [stored("T", &dataset.table), stored("S", &dataset.sites)],
        }
    }

    /// What `to_dense_mt` gives for the calls and the reference data of a dataset, which are called `V`
    /// and `B`.
    ///
    /// # Panics
    ///
    /// If the dataset has neither.
    pub fn dense(dataset: &Dataset, calls: &Frame) -> Reference {
        let source = SourceId {
            path: "vds".into(),
            version: "1".into(),
        };
        let [calls_data, blocks] = ["V", "B"].map(|name| dataset.read(&source, &name.into()));
        let value = |frame: &ModelFrame, name: &str, cell: usize| match &frame.fields[name] {
            ModelField::Values(values) => values[cell].clone(),
            ModelField::Index(_) => panic!("{name} is an index field"),
        };
        let mut mt = Reference::new(dataset);
        let (n_rows, length) = (mt.rows.len(), blocks.extents["genome"]);
        let types = calls.fields().filter(|(name, _)| ***name != *PRESENT);
        let types = types.map(|(name, ty)| match ty {
            FieldType::Value(ty) => (name.clone(), ty.clone()),
            FieldType::Index(_) => panic!("{name} is an index field"),
        });
        let types: Vec<_> = types.collect();
        for (r, row) in mt.rows.iter().enumerate() {
            let locus = match row[&mt.row_key[0]] {
                Value::Int32(locus) => usize::try_from(locus).ok(),
                _ => None,
            };
            let point = locus.filter(|locus| (1..=length).contains(locus));
            for c in 0..mt.cols.len() {
                let call = c * n_rows + r;
                let block = point.map(|point| c * length + point - 1);
                let block =
                    block.filter(|cell| value(&blocks, COVERED, *cell) == Value::Bool(true));
                let is_called = value(&calls_data, PRESENT, call) == Value::Bool(true);
                let of = |name: &Name| match (is_called, block, &**name) {
                    (true, ..) => value(&calls_data, name, call),
                    (false, Some(block), "DP") => value(&blocks, "DP", block),
                    (false, Some(_), "GT") => Value::Call(4),
                    _ => Value::NA,
                };
                let fields = types.iter().map(|(name, _)| (name.clone(), of(name)));
                mt.entries[r][c] = fields.collect();
                mt.exists[r][c] = is_called || block.is_some();
            }
        }
        mt.types[place(Axis::Entries)] = types;
        mt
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
            ragged: vec![],
            extents: [(role.into(), table.len())].into(),
            fields: fields.collect(),
        }
    }

    /// `hl.genetic_relatedness_matrix` of the first entry field that is a call, as its documentation defines
    /// it. `None` if no field is one.
    #[expect(clippy::cast_precision_loss, reason = "the numbers are small")]
    pub fn relatedness(&self) -> Option<(Name, ModelFrame)> {
        let mut fields = self.types[2].iter();
        let (call, _) = fields.find(|(_, ty)| *ty == HailType::Call)?;
        let alleles = Named::from(expr::Expr::apply("n_alt_alleles", [field(call)]));
        let of_row = |r: usize| -> Vec<Option<f64>> {
            let entries = self.exists[r].iter().enumerate();
            let entries = entries.map(|(c, exists)| {
                let (_, value) = self.value(&alleles, &self.all(r, c), &[]);
                match value {
                    Value::Int32(alleles) if *exists => Some(f64::from(alleles)),
                    _ => None,
                }
            });
            entries.collect()
        };
        let mut rows = Vec::new();
        for row in (0..self.rows.len()).map(of_row) {
            let sum: f64 = row.iter().flatten().sum();
            let mean = sum / row.iter().flatten().count() as f64;
            if mean > 0.0 && mean < 2.0 {
                let deviation = (mean * (2.0 - mean)).sqrt();
                let scale = |alleles: Option<f64>| alleles.map_or(0.0, |x| (x - mean) / deviation);
                rows.push(row.into_iter().map(scale).collect::<Vec<f64>>());
            }
        }
        let side = self.cols.len();
        let cell = |i: usize| {
            let products = rows.iter().map(|row| row[i / side] * row[i % side]);
            Value::Float64(products.sum::<f64>() / (rows.len() as f64 / 2.0))
        };
        // The roles are in the order of their names, and the matrix is symmetric.
        let cells = ModelField::Values((0..side * side).map(cell).collect());
        let matrix = ModelFrame {
            ragged: vec![],
            extents: [("row".into(), side), ("col".into(), side)].into(),
            fields: [("x".into(), cells)].into(),
        };
        Some((call.clone(), matrix))
    }

    fn check(&self, expr: &expr::Expr, results: &[HailType], of: &Named) -> TypedExpr {
        let mut env = Env::default();
        for (i, lookup) in of.lookups.iter().enumerate() {
            env.bind(looked_up(i), self.type_in_table(lookup), [].into());
        }
        for (name, ty) in self.types.iter().flatten() {
            env.bind(FieldRef::new(THIS, name), ty.clone(), [].into());
        }
        for (i, ty) in results.iter().enumerate() {
            env.bind(result(i), ty.clone(), [].into());
        }
        check(expr, &env).expect("a well-typed expression")
    }

    fn type_in_table(&self, lookup: &Lookup) -> HailType {
        let mut fields = self.tables[lookup.place].types.iter();
        let found = fields.find(|(name, _)| *name == lookup.field);
        found.expect("a field of the table").1.clone()
    }

    /// The row of the table that has the key, if there is one and the key is not `NA`.
    fn look_up(&self, lookup: &Lookup, of: &Named, at: &Fields) -> Value {
        let key = lookup.key.iter().map(|key| {
            let key = self.check(key, &[], of);
            eval(&key, &|field| at[&field.field].clone()).expect("nothing raises")
        });
        let key: Vec<Value> = key.collect();
        let table = &self.tables[lookup.place];
        let mut rows = table.rows.iter().filter(|_| !key.contains(&Value::NA));
        let found = rows.find(|row| table.key.iter().map(|name| &row[name]).eq(&key));
        found.map_or(Value::NA, |row| row[&lookup.field].clone())
    }

    /// The value of an expression, where `at` are the fields in scope and `over` those of each entry
    /// that its aggregations are over.
    fn value(&self, expr: &Named, at: &Fields, over: &[Fields]) -> (HailType, Value) {
        let results = expr.aggregations.iter();
        let (types, results): (Vec<_>, Vec<_>) =
            results.map(|one| self.aggregate(one, expr, over)).unzip();
        let value = self.check(&expr.value, &types, expr);
        let field = |field: &FieldRef| match &*field.input {
            THIS => at[&field.field].clone(),
            TABLE => self.look_up(lookup_of(expr, field), expr, at),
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
        of: &Named,
        over: &[Fields],
    ) -> (HailType, Value) {
        let args = aggregation.args.iter();
        let args = args.map(|arg| self.check(arg, &[], of));
        let args: Vec<TypedExpr> = args.collect();
        let types: Vec<HailType> = args.iter().map(|arg| arg.ty().clone()).collect();
        let aggregator = aggregators::resolve(&aggregation.aggregator, &types);
        let aggregator = aggregator.expect("a known aggregator");
        let filter = aggregation.filter.as_ref();
        let filter = filter.map(|filter| self.check(filter, &[], of));
        let mut state = aggregator.state();
        for entry in over {
            let field = |field: &FieldRef| match &*field.input {
                TABLE => self.look_up(lookup_of(of, field), of, entry),
                _ => entry[&field.field].clone(),
            };
            let value = |expr: &TypedExpr| eval(expr, &field).expect("nothing raises");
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
                    let cols = cols.clone().filter(|c| self.exists[r][*c]);
                    let over = cols.map(|c| self.all(r, c)).collect();
                    (self.rows[r].clone(), over)
                })
                .collect(),
            Axis::Cols => cols
                .map(|c| {
                    let rows = rows.clone().filter(|r| self.exists[*r][c]);
                    let over = rows.map(|r| self.all(r, c)).collect();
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
                    retain(&mut new.exists, &kept);
                } else {
                    retain(&mut new.cols, &kept);
                    new.entries.iter_mut().for_each(|row| retain(row, &kept));
                    new.exists.iter_mut().for_each(|row| retain(row, &kept));
                }
            }
            Method::KeyColsBy(key) => new.col_key.clone_from(key),
            Method::GroupRows(key, entries) => {
                let rows = self.groups(Axis::Rows);
                let value = |(at, over): &(Fields, Vec<Fields>)| {
                    let key = key.iter();
                    key.map(|(_, key)| self.value(key, at, over).1).collect()
                };
                let keys: Vec<Vec<Value>> = rows.iter().map(value).collect();
                let mut groups = keys.clone();
                // A stable sort by the last part of the key first is a sort by all of it.
                for i in (0..key.len()).rev() {
                    groups.sort_by(|a, b| a[i].sort_order(&b[i]));
                }
                groups.dedup();
                let entry = |group: &Vec<Value>, c: usize| -> Fields {
                    let rows = (0..keys.len()).filter(|r| keys[*r] == *group);
                    let rows = rows.filter(|r| self.exists[*r][c]);
                    let over: Vec<Fields> = rows.map(|r| self.all(r, c)).collect();
                    let value = |value| self.value(value, &self.cols[c], &over).1;
                    let fields = entries.iter();
                    fields.map(|(name, of)| (name.clone(), value(of))).collect()
                };
                let row = |group: &Vec<Value>| {
                    let names = key.iter().map(|(name, _)| name.clone());
                    names.zip(group.iter().cloned()).collect()
                };
                new.rows = groups.iter().map(row).collect();
                let cols = 0..self.cols.len();
                let of_group = |group| cols.clone().map(|c| entry(group, c)).collect();
                new.entries = groups.iter().map(of_group).collect();
                // Even one that nothing was aggregated into.
                new.exists = vec![vec![true; self.cols.len()]; groups.len()];
                let types = |fields: &[(Name, Named)]| {
                    let fields = fields.iter();
                    fields
                        .map(|(name, of)| (name.clone(), self.type_of(of)))
                        .collect()
                };
                new.types[place(Axis::Rows)] = types(key);
                new.types[place(Axis::Entries)] = types(entries);
                new.row_key = key.iter().map(|(name, _)| name.clone()).collect();
            }
        }
        new
    }

    fn type_of(&self, expr: &Named) -> HailType {
        let results = expr.aggregations.iter();
        let results: Vec<_> = results
            .map(|one| self.aggregate(one, expr, &[]).0)
            .collect();
        self.check(&expr.value, &results, expr).ty().clone()
    }
}

fn lookup_of<'a>(expr: &'a Named, field: &FieldRef) -> &'a Lookup {
    let i = (0..expr.lookups.len()).find(|i| looked_up(*i) == *field);
    &expr.lookups[i.expect("one of its lookups")]
}

fn retain<T>(items: &mut Vec<T>, kept: &[bool]) {
    let mut kept = kept.iter();
    items.retain(|_| *kept.next().expect("one for each"));
}

const SHAPE: Shape = Shape {
    depth: 2,
    may_raise: false,
};

/// A pipeline of up to six methods, all of them accepted, which can look up in the dataset's table and
/// group the rows.
pub fn pipeline(choices: &mut Choices, dataset: &Dataset) -> Vec<Method> {
    pipeline_on(choices, Reference::new(dataset))
}

/// The same, on any matrix table.
pub fn pipeline_on(choices: &mut Choices, mut reference: Reference) -> Vec<Method> {
    let mut methods = Vec::new();
    for step in 0..=choices.below(6) {
        let found = step == 0 && choices.one_in(3);
        let found = found.then(|| annotate_sites(choices, &reference)).flatten();
        let method = if let Some(method) = found {
            method
        } else if choices.one_in(6) {
            group_rows(choices, &reference, step)
        } else {
            method(choices, &reference, step)
        };
        reference = reference.call(&method);
        methods.push(method);
    }
    methods
}

fn group_rows(choices: &mut Choices, on: &Reference, step: usize) -> Method {
    let key = |choices: &mut Choices, i: usize| {
        let ty = choices.pick(&[HailType::Str, HailType::Bool, HailType::Int32]);
        // The rows may be in the order of their groups.
        let key = match on.row_key.get(i) {
            Some(name) if choices.one_in(3) => field(name).into(),
            _ => value(choices, on, Axis::Rows, ty),
        };
        (Name::from(format!("k{step}_{i}")), key)
    };
    let key = (0..=choices.below(2)).map(|i| key(choices, i)).collect();
    let entry = |choices: &mut Choices, i: usize| {
        let ty = values::hail_type(choices, 0);
        let entry = value(choices, on, Axis::Cols, &ty);
        (Name::from(format!("x{step}_{i}")), entry)
    };
    let entries = (0..=choices.below(2)).map(|i| entry(choices, i)).collect();
    Method::GroupRows(key, entries)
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
            .filter(|(name, _)| !on.row_key.contains(name) && !on.col_key.contains(name))
            .collect();
        // Mostly a new field, and sometimes another value for one there is.
        let replaces = choices.one_in(4) && i == 0 && !known.is_empty();
        let old = replaces.then(|| choices.pick(&known).0.clone());
        // The name that the layer gives a field of its own, so that some pipelines need it too.
        let is_new = !on
            .types
            .iter()
            .flatten()
            .any(|(name, _)| **name == *"exists");
        let clashes = i == 0 && is_new && choices.one_in(4);
        let new = || match clashes {
            true => "exists".into(),
            false => format!("x{step}_{i}").into(),
        };
        let name = old.unwrap_or_else(new);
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

/// Fields of the sites, for the methods after this one to use.
fn annotate_sites(choices: &mut Choices, on: &Reference) -> Option<Method> {
    let key = site_key(choices, on)?;
    let sites = &on.tables[1];
    let fields = (0..=choices.below(2)).map(|i| {
        let field = &choices.pick(&sites.types).0;
        let value = Named::site(sites.table.clone(), key.clone(), field);
        (Name::from(format!("x0_{i}")), value)
    });
    Some(Method::Annotate(Axis::Rows, fields.collect()))
}

/// What the sites are looked up by: mostly the first fields of the row key.
fn site_key(choices: &mut Choices, on: &Reference) -> Option<Vec<expr::Expr>> {
    let sites = &on.tables[1];
    let types = sites.key.iter().map(|name| {
        let mut types = sites.types.iter();
        &types.find(|(other, _)| other == name).expect("its key").1
    });
    let other = choices.one_in(6);
    let key = types.enumerate().map(|(i, ty)| {
        let of_type = on
            .fields(Axis::Rows)
            .iter()
            .filter(|(_, other)| other == ty);
        let names: Vec<&Name> = of_type.map(|(name, _)| name).collect();
        let own = on.row_key.get(i).filter(|name| names.contains(name));
        let name = match own {
            Some(name) if !other => name,
            _ if names.is_empty() => return None,
            _ => *choices.pick(&names),
        };
        Some(expr::Expr::field(THIS, name))
    });
    key.collect()
}

/// An expression at a row, a column or an entry, with up to three aggregations, some the same, and up
/// to two lookups.
fn value(choices: &mut Choices, on: &Reference, axis: Axis, ty: &HailType) -> Named {
    let read = |axes: &[Axis]| -> Vec<(FieldRef, HailType)> {
        let fields = axes.iter().flat_map(|axis| on.fields(*axis));
        fields
            .map(|(name, ty)| (FieldRef::new(THIS, name), ty.clone()))
            .collect()
    };
    let mut every = read(&[Axis::Entries, Axis::Rows, Axis::Cols]);
    let mut scope = read(&[axis]);
    let mut lookups = Vec::new();
    let count = choices.below(3);
    for _ in 0..count {
        let of = *choices.pick(&[Axis::Rows, Axis::Cols]);
        if of == Axis::Rows && choices.below(2) == 1 {
            let Some(key) = site_key(choices, on) else {
                break;
            };
            let (field, ty) = choices.pick(&on.tables[1].types).clone();
            let found = (looked_up(lookups.len()), ty);
            every.extend([found.clone(), found.clone(), found.clone()]);
            if of == axis {
                scope.extend([found.clone(), found.clone(), found]);
            }
            lookups.push(Lookup {
                table: on.tables[1].table.clone(),
                place: 1,
                key,
                field,
            });
            continue;
        }
        let keys = read(&[of]).into_iter();
        let keys: Vec<FieldRef> = keys
            .filter(|(_, ty)| *ty == HailType::Str)
            .map(|(field, _)| field)
            .collect();
        if keys.is_empty() {
            break;
        }
        let key = expr::Expr::Field(choices.pick(&keys).clone());
        let key = if choices.one_in(3) {
            let other = expr::Expr::Literal(HailType::Str, Value::Str("a".into()));
            expr::Expr::apply("coalesce", [key, other])
        } else {
            key
        };
        let (field, ty) = choices.pick(&on.tables[0].types).clone();
        // Often, so that an expression is likely to use it.
        let found = (looked_up(lookups.len()), ty);
        every.extend([found.clone(), found.clone(), found.clone()]);
        if of == axis {
            scope.extend([found.clone(), found.clone(), found]);
        }
        lookups.push(Lookup {
            table: on.tables[0].table.clone(),
            place: 0,
            key: vec![key],
            field,
        });
    }
    if axis == Axis::Entries {
        return Named {
            value: exprs::expr(choices, &every, ty, SHAPE),
            aggregations: vec![],
            lookups,
        };
    }
    let typing = Named {
        value: expr::Expr::Literal(HailType::Bool, Value::NA),
        aggregations: vec![],
        lookups: lookups.clone(),
    };
    let mut aggregations: Vec<Aggregation<expr::Expr>> = Vec::new();
    for i in 0..choices.below(4) {
        if i > 0 && choices.one_in(4) {
            let same = choices.pick(&aggregations).clone();
            let ty = on.aggregate(&same, &typing, &[]).0;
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
        let ty = on.aggregate(&aggregation, &typing, &[]).0;
        // Twice, so that an expression is likely to use it.
        let field = result(i);
        scope.extend([(field.clone(), ty.clone()), (field, ty)]);
        aggregations.push(aggregation);
    }
    let value = exprs::expr(choices, &scope, ty, SHAPE);
    Named {
        value,
        aggregations,
        lookups,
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
        lookups: vec![],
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
    run_on(methods, matrix_table(dataset))
}

/// The same, on any matrix table.
///
/// # Panics
///
/// If one of its methods returns an error.
pub fn run_on(methods: &[Method], mt: MatrixTable) -> MatrixTable {
    let call = |mt: MatrixTable, method: &Method| method.call(&mt).expect("an accepted method");
    methods.iter().fold(mt, call)
}
