//! Our DataFusion extensions: an aggregator as a DataFusion function, over rows or within one, a
//! table that is filled after the plan that reads it is built, partitions that are ranges of a key, a
//! union that keeps the order of its inputs, stored rows as lists, bringing rows together in a few tasks,
//! several rows for each row, storing entries as tiles, four physical rules, sending our functions and operators to another process, and short forms for building
//! plans.
//!
//! The weight of an aggregator is its last argument.
//!
//! Not built yet: windows, memory accounting, and the other plan nodes.

mod build;
mod codec;
mod expand;
mod pack;
mod pairs;
mod ranges;
mod tasks;
mod tiles;
mod union;
#[cfg(feature = "vortex")]
pub(crate) mod vortex;

use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};

use arrow::array::{Array, ArrayRef, BooleanArray, RecordBatch};
use arrow::buffer::OffsetBuffer;
use arrow::compute;
use arrow::datatypes::{DataType, Field, FieldRef, SchemaRef};
use async_trait::async_trait;
use datafusion::catalog::{MemTable, Session, TableProvider};
use datafusion::common::tree_node::{Transformed, TransformedResult, TreeNode};
use datafusion::common::{DataFusionError, Result, ScalarValue, exec_err};
use datafusion::config::ConfigOptions;
use datafusion::logical_expr::function::{AccumulatorArgs, StateFieldsArgs};
use datafusion::logical_expr::{
    Accumulator, AggregateUDF, AggregateUDFImpl, ColumnarValue, EmitTo, Expr, GroupsAccumulator,
    Operator, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, SortExpr, TableType,
    Volatility,
};
use datafusion::physical_expr::PhysicalExpr;
use datafusion::physical_expr::expressions::{BinaryExpr, Column, LambdaVariable};
use datafusion::physical_optimizer::PhysicalOptimizerRule;
use datafusion::physical_plan::buffer::BufferExec;
use datafusion::physical_plan::filter::{FilterExec, FilterExecBuilder};
use datafusion::physical_plan::projection::{ProjectionExec, ProjectionExpr};
use datafusion::physical_plan::scalar_subquery::ScalarSubqueryExec;
use datafusion::physical_plan::sorts::sort::SortExec;
use datafusion::physical_plan::sorts::sort_preserving_merge::SortPreservingMergeExec;
use datafusion::physical_plan::{ExecutionPlan, replace_children_if_necessary};
use datafusion::prelude::SessionContext;
use hail_core::aggregators::{Aggregator, GroupedState, Groups};
use hail_core::functions;

pub(crate) use build::{column, in_order, int, length, pack, places, project, unnest};
pub use codec::{Codec, TILE_OF_DOT, TILE_OF_FIRST};
pub use expand::{Expand, ExpandExec, Sends};
pub use pack::{ENTRIES_IN_A_BATCH, PackExec};
pub use pairs::{ReadPairsExec, TilePairs};
pub use ranges::{MergeSorted, RangesExec};
pub use tasks::{InTasks, InTasksExec};
pub use tiles::{ReadTilesExec, Scratch, StoreTiles, StoreTilesExec, StoredTiles};
pub use union::{OrderedUnion, OrderedUnionExec, Planner};

/// Give a session our functions, so that a plan sent to it finds them by name.
pub fn register(context: &SessionContext) {
    for function in functions::udfs() {
        context.register_udf(Arc::unwrap_or_clone(function));
    }
    for function in functions::higher_order_udfs() {
        context.register_higher_order_function(function);
    }
}

/// An aggregator with the name it is printed by, such as `each(mean)`.
#[derive(Debug)]
struct Named {
    name: String,
    aggregator: Arc<dyn Aggregator>,
    weighted: bool,
    signature: Signature,
}

impl Named {
    fn new(
        name: String,
        aggregator: Arc<dyn Aggregator>,
        weighted: bool,
        volatility: Volatility,
    ) -> Named {
        let count = aggregator.signature().args.len() + usize::from(weighted);
        let signature = if count == 0 {
            Signature::nullary(volatility)
        } else {
            Signature::any(count, volatility)
        };
        Named {
            name,
            aggregator,
            weighted,
            signature,
        }
    }

    /// The arguments, and the weight.
    fn split<'a>(&self, columns: &'a [ArrayRef]) -> (&'a [ArrayRef], Option<&'a ArrayRef>) {
        match columns.split_last() {
            Some((weight, args)) if self.weighted => (args, Some(weight)),
            _ => (columns, None),
        }
    }

    /// Update the groups that these rows have, but for the rows a `FILTER` drops.
    fn update(
        &self,
        state: &mut dyn GroupedState,
        columns: &[ArrayRef],
        groups: &[usize],
        filter: Option<&BooleanArray>,
        count: usize,
    ) -> Result<()> {
        let Some(filter) = filter else {
            let (args, weights) = self.split(columns);
            let groups = Groups::Explicit(groups);
            return state.update(args, groups, weights, count).map_err(failed);
        };
        let kept = |row: &usize| filter.is_valid(*row) && filter.value(*row);
        let rows = (0..groups.len()).filter(kept);
        let groups: Vec<usize> = rows.map(|row| groups[row]).collect();
        let columns = columns
            .iter()
            .map(|column| Ok(compute::filter(column, filter)?));
        let columns = columns.collect::<Result<Vec<_>>>()?;
        self.update(state, &columns, &groups, None, count)
    }

    fn result(&self) -> DataType {
        self.aggregator.signature().result.arrow()
    }
}

impl PartialEq for Named {
    fn eq(&self, other: &Named) -> bool {
        self.name == other.name
            && self.weighted == other.weighted
            && self.aggregator.signature() == other.aggregator.signature()
    }
}

impl Eq for Named {}

impl Hash for Named {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
        self.weighted.hash(state);
    }
}

fn failed(error: impl std::error::Error + Send + Sync + 'static) -> DataFusionError {
    DataFusionError::External(Box::new(error))
}

/// The aggregator over the rows of a group.
pub fn aggregate_udf(
    name: String,
    aggregator: Arc<dyn Aggregator>,
    weighted: bool,
) -> AggregateUDF {
    AggregateUDF::new_from_impl(OverRows(Named::new(
        name,
        aggregator,
        weighted,
        Volatility::Immutable,
    )))
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct OverRows(Named);

impl OverRows {
    fn named(&self) -> Named {
        Named::new(
            self.0.name.clone(),
            Arc::clone(&self.0.aggregator),
            self.0.weighted,
            Volatility::Immutable,
        )
    }
}

impl AggregateUDFImpl for OverRows {
    fn name(&self) -> &str {
        &self.0.name
    }

    fn signature(&self) -> &Signature {
        &self.0.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(self.0.result())
    }

    fn accumulator(&self, _: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        Ok(Box::new(OneGroup {
            state: self.0.aggregator.state(),
            aggregator: self.named(),
        }))
    }

    fn groups_accumulator_supported(&self, _: AccumulatorArgs) -> bool {
        true
    }

    fn create_groups_accumulator(&self, _: AccumulatorArgs) -> Result<Box<dyn GroupsAccumulator>> {
        Ok(Box::new(ManyGroups {
            state: self.0.aggregator.state(),
            aggregator: self.named(),
            count: 0,
        }))
    }

    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        let states = self.0.aggregator.signature().state.iter().enumerate();
        Ok(states
            .map(|(i, ty)| {
                let name = format!("{}[{i}]", args.name);
                Arc::new(Field::new(name, ty.arrow(), true))
            })
            .collect())
    }
}

struct OneGroup {
    aggregator: Named,
    state: Box<dyn GroupedState>,
}

impl std::fmt::Debug for OneGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.aggregator.name)
    }
}

/// Rows that are all in one group.
fn one_group(rows: &OffsetBuffer<i32>) -> Groups<'_> {
    Groups::Runs {
        groups: &[0],
        offsets: rows,
    }
}

impl Accumulator for OneGroup {
    fn update_batch(&mut self, columns: &[ArrayRef]) -> Result<()> {
        let (args, weights) = self.aggregator.split(columns);
        let Some(rows) = columns.first().map(|column| column.len()) else {
            return exec_err!("{} has no argument to count rows by", self.aggregator.name);
        };
        let rows = OffsetBuffer::from_lengths([rows]);
        self.state
            .update(args, one_group(&rows), weights, 1)
            .map_err(failed)
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        let rows = OffsetBuffer::from_lengths([states[0].len()]);
        self.state
            .merge(states, one_group(&rows), 1)
            .map_err(failed)
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        let states = self.state.partial(1);
        states
            .iter()
            .map(|state| ScalarValue::try_from_array(state, 0))
            .collect()
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        ScalarValue::try_from_array(&self.state.finish(1), 0)
    }

    fn size(&self) -> usize {
        size_of_val(self)
    }
}

/// The groups of a `GROUP BY`, which DataFusion numbers.
struct ManyGroups {
    aggregator: Named,
    state: Box<dyn GroupedState>,
    /// The number of groups there are.
    count: usize,
}

impl ManyGroups {
    /// The states of the groups to give out, which are the first. The others are numbered from 0 again.
    fn take(&mut self, emit: EmitTo) -> Result<Vec<ArrayRef>> {
        let states = self.state.partial(self.count);
        let first = match emit {
            EmitTo::All => self.count,
            EmitTo::First(first) => first,
        };
        self.count -= first;
        if let Some(mut taken) = self.state.split(first) {
            return Ok(taken.partial(first));
        }
        if self.count > 0 {
            let rest = states.iter().map(|state| state.slice(first, self.count));
            let groups: Vec<usize> = (0..self.count).collect();
            self.state
                .merge(
                    &rest.collect::<Vec<_>>(),
                    Groups::Explicit(&groups),
                    self.count,
                )
                .map_err(failed)?;
        }
        Ok(states.iter().map(|state| state.slice(0, first)).collect())
    }
}

impl GroupsAccumulator for ManyGroups {
    fn update_batch(
        &mut self,
        columns: &[ArrayRef],
        groups: &[usize],
        filter: Option<&BooleanArray>,
        count: usize,
    ) -> Result<()> {
        self.count = count;
        let state = self.state.as_mut();
        self.aggregator
            .update(state, columns, groups, filter, count)
    }

    fn merge_batch(&mut self, states: &[ArrayRef], groups: &[usize], count: usize) -> Result<()> {
        self.count = count;
        let groups = Groups::Explicit(groups);
        self.state.merge(states, groups, count).map_err(failed)
    }

    fn state(&mut self, emit: EmitTo) -> Result<Vec<ArrayRef>> {
        self.take(emit)
    }

    fn evaluate(&mut self, emit: EmitTo) -> Result<ArrayRef> {
        if let EmitTo::All = emit {
            return Ok(self.state.finish(std::mem::take(&mut self.count)));
        }
        if let EmitTo::First(first) = emit
            && let Some(mut taken) = self.state.split(first)
        {
            self.count -= first;
            return Ok(taken.finish(first));
        }
        let states = self.take(emit)?;
        let count = states[0].len();
        let groups: Vec<usize> = (0..count).collect();
        let mut first = self.aggregator.aggregator.state();
        first
            .merge(&states, Groups::Explicit(&groups), count)
            .map_err(failed)?;
        Ok(first.finish(count))
    }

    fn convert_to_state(
        &self,
        columns: &[ArrayRef],
        filter: Option<&BooleanArray>,
    ) -> Result<Vec<ArrayRef>> {
        let count = columns.first().map_or(0, |column| column.len());
        let groups: Vec<usize> = (0..count).collect();
        let mut state = self.aggregator.aggregator.state();
        self.aggregator
            .update(state.as_mut(), columns, &groups, filter, count)?;
        Ok(state.partial(count))
    }

    fn size(&self) -> usize {
        size_of_val(self)
    }
}

/// The aggregator within each row, whose arguments are lists. Every row is a group.
///
/// It is declared volatile so that it runs once on each row. DataFusion moves a filter on its result
/// below the projection that computes it, by writing it out again wherever the filter uses it.
pub fn in_row_udf(name: String, aggregator: Arc<dyn Aggregator>, weighted: bool) -> ScalarUDF {
    ScalarUDF::new_from_impl(InRow(Named::new(
        name,
        aggregator,
        weighted,
        Volatility::Volatile,
    )))
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct InRow(Named);

impl ScalarUDFImpl for InRow {
    fn name(&self) -> &str {
        &self.0.name
    }

    fn signature(&self) -> &Signature {
        &self.0.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(self.0.result())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let rows = args.number_rows;
        let columns = args
            .args
            .iter()
            .map(|column| column.to_array(rows))
            .collect::<Result<Vec<_>>>()?;
        let (args, weights) = self.0.split(&columns);
        let groups: Vec<usize> = (0..rows).collect();
        let mut state = self.0.aggregator.state();
        state
            .update(args, Groups::Explicit(&groups), weights, rows)
            .map_err(failed)?;
        Ok(ColumnarValue::Array(state.finish(rows)))
    }
}

/// The rows of a materialized frame. The plans that read it are built before it is filled.
#[derive(Debug)]
pub struct Materialized {
    schema: SchemaRef,
    sorted_by: Vec<SortExpr>,
    partitions: OnceLock<Vec<Vec<RecordBatch>>>,
}

impl Materialized {
    pub fn new(schema: SchemaRef, sorted_by: Vec<SortExpr>) -> Materialized {
        Materialized {
            schema,
            sorted_by,
            partitions: OnceLock::new(),
        }
    }

    /// Give it its rows, which only the first call does.
    pub fn fill(&self, partitions: Vec<Vec<RecordBatch>>) {
        let _ = self.partitions.set(partitions);
    }
}

#[async_trait]
impl TableProvider for Materialized {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }

    fn table_type(&self) -> TableType {
        TableType::Temporary
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&[usize]>,
        filters: &[Expr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let Some(partitions) = self.partitions.get() else {
            return exec_err!("a materialized frame is read before it has run");
        };
        let table = MemTable::try_new(self.schema(), partitions.clone())?;
        let table = if self.sorted_by.is_empty() {
            table
        } else {
            table.with_sort_order(vec![self.sorted_by.clone()])
        };
        table.scan(state, projection, filters, limit).await
    }
}

/// Lets every partition of a result run to its end, whichever the last merge is reading.
///
/// Our partitions are ranges of rows in order, so the merge reads one after another, and would hold
/// back all the others once they have a batch ready. What is buffered is the result, which is
/// collected in any case. DataFusion does the same where it removes a sort from below a merge.
#[derive(Debug)]
pub struct BufferLastMerge;

impl PhysicalOptimizerRule for BufferLastMerge {
    fn optimize(
        &self,
        plan: Arc<dyn ExecutionPlan>,
        config: &ConfigOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        if let Some(with_values) = plan.downcast_ref::<ScalarSubqueryExec>() {
            // It passes on the rows of its first child. The others are small frames.
            let mut children: Vec<_> = plan.children().into_iter().map(Arc::clone).collect();
            children[0] = self.optimize(Arc::clone(with_values.input()), config)?;
            return replace_children_if_necessary(plan, children);
        }
        let Some(merge) = plan.downcast_ref::<SortPreservingMergeExec>() else {
            return Ok(plan);
        };
        let input = Arc::clone(merge.input());
        if input.is::<SortExec>() || input.is::<BufferExec>() {
            return Ok(plan);
        }
        let capacity = config.execution.sort_pushdown_buffer_capacity;
        let merge = SortPreservingMergeExec::new(
            merge.expr().clone(),
            Arc::new(BufferExec::new(input, capacity)),
        );
        Ok(Arc::new(merge))
    }

    fn name(&self) -> &'static str {
        "buffer_last_merge"
    }

    fn schema_check(&self) -> bool {
        true
    }
}

/// Numbers the parameters of lambdas far past the columns of any input. It has to run before the
/// other physical rules.
///
/// DataFusion numbers a parameter from the width of the input, and does not renumber it when a rule
/// moves the expression onto another input. On a wider input, the parameter's number is then that of
/// a column. Only the order of the numbers matters, so a number that no column reaches stays right.
///
/// It can be deleted once <https://github.com/apache/datafusion/issues/24372> is fixed.
#[derive(Debug)]
pub struct NumberParametersLast;

const PAST_EVERY_COLUMN: usize = 1 << 31;

impl NumberParametersLast {
    fn renumber(expr: &Arc<dyn PhysicalExpr>) -> Result<Transformed<Arc<dyn PhysicalExpr>>> {
        Arc::clone(expr).transform_up(|expr| match expr.downcast_ref::<LambdaVariable>() {
            Some(variable) if variable.index() < PAST_EVERY_COLUMN => {
                let index = PAST_EVERY_COLUMN + variable.index();
                let field = Arc::clone(variable.field());
                Ok(Transformed::yes(Arc::new(LambdaVariable::new(
                    index, field,
                ))))
            }
            _ => Ok(Transformed::no(expr)),
        })
    }
}

impl PhysicalOptimizerRule for NumberParametersLast {
    fn optimize(
        &self,
        plan: Arc<dyn ExecutionPlan>,
        _: &ConfigOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        plan.transform_up(|plan| {
            // The other nodes keep their expressions, or are not moved onto another input.
            if let Some(projection) = plan.downcast_ref::<ProjectionExec>() {
                let mut changed = false;
                let mut columns = Vec::with_capacity(projection.expr().len());
                for column in projection.expr() {
                    let renumbered = Self::renumber(&column.expr)?;
                    changed |= renumbered.transformed;
                    columns.push(ProjectionExpr::new(renumbered.data, column.alias.clone()));
                }
                if changed {
                    let input = Arc::clone(projection.input());
                    let projection = ProjectionExec::try_new(columns, input)?;
                    return Ok(Transformed::yes(Arc::new(projection)));
                }
            } else if let Some(filter) = plan.downcast_ref::<FilterExec>() {
                let renumbered = Self::renumber(filter.predicate())?;
                if renumbered.transformed {
                    let filter = FilterExecBuilder::from(filter)
                        .with_predicate(renumbered.data)
                        .build()?;
                    return Ok(Transformed::yes(Arc::new(filter)));
                }
            }
            Ok(Transformed::no(plan))
        })
        .data()
    }

    fn name(&self) -> &'static str {
        "number_parameters_last"
    }

    fn schema_check(&self) -> bool {
        true
    }
}

/// Writes a filter by `f(s) = s` as `s = f(s)`. It has to run before the rules that place sorts.
///
/// DataFusion replaces one side of an equality by the other in the sorts above it, and keeps the side
/// on the left. If that is `f(s)`, it does so again inside `f(s)`, and then rejects its own plan
/// because it does not find the sort by `s`. A column has nothing inside it.
#[derive(Debug)]
pub struct ColumnsFirst;

impl PhysicalOptimizerRule for ColumnsFirst {
    fn optimize(
        &self,
        plan: Arc<dyn ExecutionPlan>,
        _: &ConfigOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        plan.transform_up(|plan| {
            let Some(filter) = plan.downcast_ref::<FilterExec>() else {
                return Ok(Transformed::no(plan));
            };
            let turned = Arc::clone(filter.predicate()).transform_up(|expr| {
                let equality = expr.downcast_ref::<BinaryExpr>().filter(|equality| {
                    *equality.op() == Operator::Eq
                        && equality.right().is::<Column>()
                        && !equality.left().is::<Column>()
                });
                let Some(equality) = equality else {
                    return Ok(Transformed::no(expr));
                };
                let (left, right) = (equality.left(), equality.right());
                let turned = BinaryExpr::new(Arc::clone(right), Operator::Eq, Arc::clone(left));
                Ok(Transformed::yes(Arc::new(turned)))
            })?;
            if !turned.transformed {
                return Ok(Transformed::no(plan));
            }
            let filter = FilterExecBuilder::from(filter)
                .with_predicate(turned.data)
                .build()?;
            Ok(Transformed::yes(Arc::new(filter)))
        })
        .data()
    }

    fn name(&self) -> &'static str {
        "columns_first"
    }

    fn schema_check(&self) -> bool {
        true
    }
}
