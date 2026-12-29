//! Short forms for the expressions and steps of a logical plan that we write often.

use std::sync::Arc;

use arrow::datatypes::DataType;
use datafusion::common::{Column, NullHandling, Result, UnnestOptions};
use datafusion::functions_aggregate::expr_fn::array_agg;
use datafusion::functions_nested::expr_fn::{array_length, range};
use datafusion::logical_expr::{
    Expr as DfExpr, ExprFunctionExt, LogicalPlan, LogicalPlanBuilder, SortExpr, cast, lit,
};
use hail_core::functions::lists::unshared;
use hail_core::functions::{if_else, literal};
use hail_core::layout::COORDINATE;
use hail_core::types::{HailType, Name, Value};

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
