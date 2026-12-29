//! Expressions and plan steps over relations whose nested variables are dense lists.
//!
//! Not built yet: every layout but the dense one, a list over one variable next to one over two, and the
//! primitives that join.

use std::collections::BTreeMap;
use std::sync::Arc;

use arrow::datatypes::{DataType, Field};
use datafusion::common::{Column, NullHandling, Result, ScalarValue, UnnestOptions};
use datafusion::functions_aggregate::expr_fn::array_agg;
use datafusion::functions_nested::expr_fn::{array_length, array_repeat, array_resize, range};
use datafusion::logical_expr::{Expr as DfExpr, ExprFunctionExt, LogicalPlan, LogicalPlanBuilder};
use datafusion::logical_expr::{SortExpr, cast, lit};
use hail_core::aggregators::{self, Aggregator, WeightType};
use hail_core::expr::{FieldRef, TypedExpr, translate};
use hail_core::frames::{Measure, Term};
use hail_core::functions::lists::{element, tile_or, unshared, zip_map};
use hail_core::functions::{if_else, literal};
use hail_core::layout::COORDINATE;
use hail_core::types::{HailType, Name, Value};

use crate::df_ext::{TILE_OF_DOT, aggregate_udf, in_row_udf};

/// A column by its name, whatever is in the name.
pub fn column(name: &str) -> DfExpr {
    DfExpr::Column(Column::from_name(name))
}

pub fn int(value: usize) -> DfExpr {
    lit(i64::try_from(value).unwrap_or(i64::MAX))
}

pub fn length(list: DfExpr) -> DfExpr {
    cast(array_length(list), COORDINATE.arrow())
}

/// `0..length`, as a list.
pub fn places(length: DfExpr) -> DfExpr {
    range(int(0), length, int(1))
}

/// How a statement reads a field: one value on each row, or a list over a variable.
#[derive(Clone, Debug)]
pub struct Read {
    pub expr: DfExpr,
    pub over: Option<Name>,
}

/// What the expressions of a statement can read.
#[derive(Clone, Debug, Default)]
pub struct Scope {
    pub reads: BTreeMap<FieldRef, Read>,
    /// The fields that are read as tiles: lists over one variable of lists over another.
    pub tiles: BTreeMap<FieldRef, (DfExpr, [Name; 2])>,
    /// The length of the lists over each nested variable.
    pub lengths: BTreeMap<Name, DfExpr>,
    /// For each variable over the points of a continuous dimension, the lists of where its runs start and end,
    /// and the type of a point.
    pub runs: BTreeMap<Name, ([DfExpr; 2], DataType)>,
}

impl Scope {
    fn length(&self, var: &Name) -> DfExpr {
        self.lengths[var].clone()
    }

    /// The value on each row of an expression that reads no list.
    pub fn value(&self, expr: &TypedExpr) -> DfExpr {
        translate(expr, &|field| self.reads[field].expr.clone())
    }

    /// The values of an expression along a nested variable, as a list.
    pub fn list(&self, expr: &TypedExpr, var: &Name) -> DfExpr {
        let (mut lists, value) = self.along_lists(expr, var);
        if lists.is_empty() {
            return array_repeat(value, self.length(var));
        }
        if let hail_core::expr::TypedKind::Field(_) = expr.kind() {
            return lists.remove(0);
        }
        zip_map(lists, value)
    }

    /// The lists that an expression reads along a variable, and its value given an element of each.
    fn along_lists(&self, expr: &TypedExpr, var: &Name) -> (Vec<DfExpr>, DfExpr) {
        let types = types_read(expr);
        let mut lists: Vec<(FieldRef, DfExpr)> = Vec::new();
        for (field, _) in &types {
            let read = &self.reads[field];
            if read.over.as_ref() == Some(var) {
                lists.push((field.clone(), read.expr.clone()));
            }
        }
        let value = translate(
            expr,
            &|field| match lists.iter().position(|(list, _)| list == field) {
                Some(i) => element(i, &type_of(&types, field)),
                None => self.reads[field].expr.clone(),
            },
        );
        (lists.into_iter().map(|(_, list)| list).collect(), value)
    }

    /// The weight of what a term sends, along a nested variable if there is one. A run weighs what its measure
    /// says, where the condition holds.
    fn weight(&self, term: &Term, var: Option<&Name>) -> Option<DfExpr> {
        let weight = term.weight.as_ref();
        let Some(Measure::BasePairs(measured)) = &term.measure else {
            return weight.map(|weight| self.along(weight, var));
        };
        let (ends, point) = &self.runs[measured];
        let (mut lists, condition) = match weight {
            Some(weight) => {
                let (lists, condition) = self.along_lists(weight, measured);
                (lists, Some(condition))
            }
            None => (vec![], None),
        };
        let [lo, hi] = [0, 1].map(|end| element(lists.len() + end, point));
        lists.extend(ends.iter().cloned());
        Some(zip_map(lists, base_pairs([lo, hi], condition)))
    }

    /// The same where each row is one run.
    pub fn weight_of_run(&self, term: &Term, ends: [DfExpr; 2]) -> DfExpr {
        base_pairs(ends, term.weight.as_ref().map(|weight| self.value(weight)))
    }

    /// The values of an expression over two nested variables, as a tile. It reads tiles over them, and values
    /// that are the same for all. `None` if it reads something else.
    pub fn tile(&self, expr: &TypedExpr, vars: [&Name; 2]) -> Option<DfExpr> {
        let types = types_read(expr);
        let mut tiles: Vec<(FieldRef, DfExpr)> = Vec::new();
        for (field, _) in &types {
            match self.tiles.get(field) {
                Some((tile, over)) if over.each_ref() == vars => {
                    tiles.push((field.clone(), tile.clone()));
                }
                None if self.reads[field].over.is_none() => {}
                _ => return None,
            }
        }
        if tiles.is_empty() {
            return None;
        }
        if let hail_core::expr::TypedKind::Field(_) = expr.kind() {
            return Some(tiles.remove(0).1);
        }
        let ty = |field: &FieldRef| type_of(&types, field);
        let cell = translate(
            expr,
            &|field| match tiles.iter().position(|(tile, _)| tile == field) {
                Some(i) => element(i, &ty(field)),
                None => self.reads[field].expr.clone(),
            },
        );
        let rows = tiles.iter().enumerate().map(|(i, (field, _))| {
            let row = Field::new_list_field(ty(field), true);
            element(i, &DataType::List(Arc::new(row)))
        });
        let row = zip_map(rows.collect(), cell);
        Some(zip_map(
            tiles.into_iter().map(|(_, tile)| tile).collect(),
            row,
        ))
    }

    /// A function of some fields, for each row, or for each place of a nested variable that one of them
    /// is over.
    pub fn apply(
        &self,
        fields: &[(&FieldRef, DataType)],
        var: Option<&Name>,
        function: impl FnOnce(Vec<DfExpr>) -> DfExpr,
    ) -> DfExpr {
        let mut lists = Vec::new();
        let args = fields.iter().map(|(field, ty)| {
            let read = &self.reads[*field];
            if var.is_none() || read.over.as_ref() != var {
                return read.expr.clone();
            }
            lists.push(read.expr.clone());
            element(lists.len() - 1, ty)
        });
        let value = function(args.collect());
        if lists.is_empty() {
            value
        } else {
            zip_map(lists, value)
        }
    }

    fn along(&self, expr: &TypedExpr, var: Option<&Name>) -> DfExpr {
        match var {
            Some(var) => self.list(expr, var),
            None => self.value(expr),
        }
    }
}

/// How long a run is, where the condition holds.
fn base_pairs([lo, hi]: [DfExpr; 2], condition: Option<DfExpr>) -> DfExpr {
    let length = cast(hi - lo, WeightType::Natural.arrow());
    match condition {
        Some(condition) => if_else(condition, length, lit(ScalarValue::UInt64(None))),
        None => length,
    }
}

/// The fields that an expression reads, in the order in which it does.
fn types_read(expr: &TypedExpr) -> Vec<(FieldRef, HailType)> {
    fn add(expr: &TypedExpr, found: &mut Vec<(FieldRef, HailType)>) {
        use hail_core::expr::TypedKind;
        match expr.kind() {
            TypedKind::Field(field) if found.iter().any(|(other, _)| other == field) => {}
            TypedKind::Field(field) => found.push((field.clone(), expr.ty().clone())),
            kind => kind.children().for_each(|child| add(child, found)),
        }
    }
    let mut found = Vec::new();
    add(expr, &mut found);
    found
}

fn type_of(types: &[(FieldRef, HailType)], field: &FieldRef) -> DataType {
    let mut types = types.iter();
    let (_, ty) = types.find(|(other, _)| other == field).expect("it is read");
    ty.arrow()
}

/// What an aggregator does with the nested variables of its arguments.
#[derive(Clone, Copy, Debug)]
pub enum Nested<'a> {
    None,
    /// `over`: it is reduced.
    Reduced(&'a Name),
    /// `each`: there is a result for each of its places.
    Kept(&'a Name),
    /// `tile`: there is a result for each two places. The first argument of `dot` is over the first variable,
    /// and the second is over the other.
    Tile([&'a Name; 2]),
}

/// An aggregator with its arguments, ready to run within a row or over rows.
#[derive(Debug)]
pub struct Call {
    name: String,
    aggregator: Arc<dyn Aggregator>,
    weighted: bool,
    args: Vec<DfExpr>,
    /// How long the result is along each variable that is kept, and an element of it that nothing reached.
    empty: Option<(Vec<DfExpr>, DfExpr)>,
}

impl Call {
    pub fn new(name: &str, term: &Term, nested: Nested, scope: &Scope) -> Call {
        let args = &term.args;
        let is_weighted = term.weight.is_some() || term.measure.is_some();
        let types: Vec<HailType> = args.iter().map(|arg| arg.ty().clone()).collect();
        let leaf = aggregators::resolve(name, &types).expect("the type checker found it");
        let empty = |vars: &[&Name]| {
            let empty = literal(&leaf.signature().result, &leaf.empty());
            (vars.iter().map(|var| scope.length(var)).collect(), empty)
        };
        let var = match nested {
            Nested::Tile(vars) => {
                assert!(name == "dot" && !is_weighted, "a tile is of a plain dot");
                let args = args.iter().zip(vars);
                return Call {
                    name: TILE_OF_DOT.into(),
                    aggregator: aggregators::tile_of_dot(),
                    weighted: false,
                    args: args.map(|(arg, var)| scope.list(arg, var)).collect(),
                    empty: Some(empty(&vars)),
                };
            }
            Nested::None => None,
            Nested::Reduced(var) | Nested::Kept(var) => Some(var),
        };
        // Nothing varies along the variable, so all of its places are one update.
        if let (Nested::Reduced(var), [], false) = (nested, &args[..], is_weighted)
            && leaf.properties().scalars.accepts(WeightType::Natural)
        {
            let count = cast(scope.length(var), WeightType::Natural.arrow());
            return Call {
                name: name.into(),
                aggregator: leaf,
                weighted: true,
                args: vec![count],
                empty: None,
            };
        }
        let mut columns: Vec<DfExpr> = args.iter().map(|arg| scope.along(arg, var)).collect();
        match (scope.weight(term, var), var) {
            (Some(weight), _) => columns.push(weight),
            // Something has to say how many rows or places there are.
            (None, Some(var)) if args.is_empty() => {
                columns.push(array_repeat(lit(true), scope.length(var)));
            }
            (None, None) if args.is_empty() => columns.push(lit(true)),
            (None, _) => {}
        }
        let weighted = columns.len() > args.len();
        let (name, aggregator, empty) = match nested {
            Nested::None => (name.into(), leaf, None),
            Nested::Reduced(_) => (format!("over({name})"), aggregators::over(leaf), None),
            Nested::Kept(var) => {
                let empty = empty(&[var]);
                (
                    format!("each({name})"),
                    aggregators::each(leaf),
                    Some(empty),
                )
            }
            Nested::Tile(_) => unreachable!("it was made above"),
        };
        Call {
            name,
            aggregator,
            weighted,
            args: columns,
            empty,
        }
    }

    pub fn in_row(self) -> DfExpr {
        in_row_udf(self.name, self.aggregator, self.weighted).call(self.args)
    }

    /// The aggregate, and what finishes it, given the aggregate's column.
    pub fn over_rows(self) -> (DfExpr, impl FnOnce(DfExpr) -> DfExpr) {
        let aggregate = aggregate_udf(self.name, self.aggregator, self.weighted).call(self.args);
        (aggregate, move |result| match self.empty {
            // If no row reached the aggregate, it has seen no list.
            Some((mut lengths, empty)) => match lengths.pop() {
                Some(cols) if !lengths.is_empty() => {
                    tile_or(result, lengths.remove(0), cols, empty)
                }
                Some(length) => array_resize(result, length, empty),
                None => result,
            },
            None => result,
        })
    }
}

/// The values of the rows as one list, in the order of the columns of a coordinate, and what finishes
/// it.
pub fn pack(
    value: DfExpr,
    ty: &HailType,
    coordinate: Vec<DfExpr>,
) -> Result<(DfExpr, impl FnOnce(DfExpr) -> DfExpr)> {
    let aggregate = array_agg(value).order_by(in_order(coordinate)).build()?;
    let none = literal(&HailType::array(ty.clone()), &Value::Array(vec![]));
    // DataFusion gives NULL and not an empty list if there is no row.
    let finish = |list: DfExpr| if_else(list.clone().is_null(), none, list);
    Ok((aggregate, finish))
}

/// The order of the coordinates that these columns hold, where `NA` is last.
pub fn in_order(columns: Vec<DfExpr>) -> Vec<SortExpr> {
    let columns = columns.into_iter();
    columns.map(|column| column.sort(true, false)).collect()
}

pub fn project(plan: LogicalPlan, columns: Vec<(Name, DfExpr)>) -> Result<LogicalPlan> {
    let columns = columns.into_iter().map(|(name, expr)| match &expr {
        DfExpr::Column(column) if column.name == *name => expr,
        _ => expr.alias(name.as_ref()),
    });
    LogicalPlanBuilder::from(plan).project(columns)?.build()
}

/// One row for each place of these lists, which have one length on each row.
///
/// DataFusion copies the elements. If they are lists, such as the rows of a tile, it is given them as
/// shared ones, so that it copies where each is.
pub fn unnest(plan: LogicalPlan, lists: &[Name]) -> Result<LogicalPlan> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    for field in plan.schema().fields() {
        let name = Name::from(field.name().as_str());
        let mut columns = [column(&name), column(&name)];
        if let DataType::List(row) = field.data_type()
            && let DataType::List(element) = row.data_type()
            && lists.contains(&name)
        {
            let view = DataType::ListView(Arc::clone(element));
            let rows = DataType::List(Arc::new(row.as_ref().clone().with_data_type(view)));
            let [before, after] = &mut columns;
            *before = cast(before.clone(), rows);
            *after = unshared(after.clone());
        }
        let [of_list, of_row] = columns;
        before.push((name.clone(), of_list));
        after.push((name, of_row));
    }
    let plan = project(plan, before)?;
    let columns = lists
        .iter()
        .map(|list| Column::from_name(list.as_ref()))
        .collect();
    let options = UnnestOptions::new().with_null_handling(NullHandling::Drop);
    let plan = LogicalPlanBuilder::from(plan)
        .unnest_columns_with_options(columns, options)?
        .build()?;
    project(plan, after)
}
