//! Joining two inputs that are in the order of the join key, with no sort and no exchange: an operator
//! whose partitions are ranges of a key, and a rule that chooses a merge join for such inputs.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use arrow::array::{ArrayRef, DynComparator, RecordBatch, make_comparator};
use arrow::compute::SortOptions;
use arrow::datatypes::DataType;
use datafusion::common::config::ConfigOptions;
use datafusion::common::tree_node::{Transformed, TransformedResult, TreeNode, TreeNodeRecursion};
use datafusion::common::{Result, ScalarValue, SplitPoint, internal_datafusion_err};
use datafusion::datasource::physical_plan::{FileScanConfig, FileScanConfigBuilder};
use datafusion::datasource::source::DataSourceExec;
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::logical_expr::Operator;
use datafusion::physical_expr::expressions::{BinaryExpr, Column, IsNullExpr, lit};
use datafusion::physical_expr::{
    LexOrdering, Partitioning, PhysicalExpr, PhysicalSortExpr, RangePartitioning,
};
use datafusion::physical_optimizer::PhysicalOptimizerRule;
use datafusion::physical_plan::filter_pushdown::{FilterDescription, FilterPushdownPhase};
use datafusion::physical_plan::joins::{HashJoinExec, SortMergeJoinExec};
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    ChildrenPropertiesMode, DisplayAs, DisplayFormatType, ExecutionPlan, ExecutionPlanProperties,
    PlanProperties, ReplaceChildrenOptions,
};
use futures::{TryStreamExt, future, stream};

/// The order of every key we store: `NA` is last.
pub const KEY_ORDER: SortOptions = SortOptions {
    descending: false,
    nulls_first: false,
};

pub(super) fn in_key_order(
    columns: impl IntoIterator<Item = Arc<dyn PhysicalExpr>>,
) -> Option<LexOrdering> {
    let columns = columns.into_iter();
    LexOrdering::new(columns.map(|expr| PhysicalSortExpr::new(expr, KEY_ORDER)))
}

/// The rows of each partition whose key is in the range of that partition.
///
/// A partition of the input is in the order of the key, and has every row of its range. It can have
/// rows of its neighbours too, since a file that crosses a cut is read for both sides of it. A scan of files
/// is given the range as a filter, and skips what it can.
#[derive(Clone, Debug)]
pub struct RangesExec {
    input: Arc<dyn ExecutionPlan>,
    /// The columns that the rows are in the order of.
    key: Vec<usize>,
    /// Where each partition but the first starts, by the first fields of the key.
    cuts: Vec<Vec<ScalarValue>>,
    /// How many rows the input has in a batch, if not as many as the plan.
    rows_in_a_batch: Option<usize>,
    properties: Arc<PlanProperties>,
}

impl RangesExec {
    pub fn try_new(
        input: Arc<dyn ExecutionPlan>,
        key: Vec<usize>,
        cuts: Vec<Vec<ScalarValue>>,
    ) -> Result<RangesExec> {
        let schema = input.schema();
        let columns = key.iter().map(|&i| -> Arc<dyn PhysicalExpr> {
            Arc::new(Column::new(schema.field(i).name(), i))
        });
        let order = in_key_order(columns);
        let order = order.ok_or_else(|| internal_datafusion_err!("a range of no key"))?;
        let mut equivalences = input.equivalence_properties().clone();
        equivalences.add_ordering(order.clone());
        let length = cuts.first().map_or(key.len(), Vec::len);
        let of_cuts = LexOrdering::new(order.into_iter().take(length));
        let of_cuts = of_cuts.ok_or_else(|| internal_datafusion_err!("a cut by no key"))?;
        let splits = cuts.iter().cloned().map(SplitPoint::new).collect();
        let properties = PlanProperties::new(
            equivalences,
            Partitioning::Range(RangePartitioning::try_new(of_cuts, splits)?),
            input.pipeline_behavior(),
            input.boundedness(),
        );
        Ok(RangesExec {
            input,
            key,
            cuts,
            rows_in_a_batch: None,
            properties: Arc::new(properties),
        })
    }

    pub fn with_rows_in_a_batch(mut self, rows: Option<usize>) -> RangesExec {
        self.rows_in_a_batch = rows;
        self
    }

    pub fn rows_in_a_batch(&self) -> Option<usize> {
        self.rows_in_a_batch
    }

    pub(super) fn key(&self) -> &[usize] {
        &self.key
    }

    pub(super) fn cuts(&self) -> &[Vec<ScalarValue>] {
        &self.cuts
    }

    /// The cuts that a partition is between.
    fn ends(&self, partition: usize) -> [Option<&Vec<ScalarValue>>; 2] {
        let from = partition.checked_sub(1).map(|cut| &self.cuts[cut]);
        [from, self.cuts.get(partition)]
    }

    /// The scan with the range of a partition as one more filter, if the input is a scan that can use
    /// it. It reads the row groups of Parquet, or the pieces of Vortex, that the range overlaps.
    fn scan_of(&self, partition: usize) -> Option<Arc<dyn ExecutionPlan>> {
        let scan = self.input.downcast_ref::<DataSourceExec>()?;
        let files = scan.data_source().downcast_ref::<FileScanConfig>()?;
        let source = files.file_source();
        // The columns of the files, and not those that the scan returns.
        let returned = source.projection()?.as_ref();
        let key = self.key.iter().map(|&i| {
            let expr = &returned.get(i)?.expr;
            expr.downcast_ref::<Column>().map(|_| Arc::clone(expr))
        });
        let key: Vec<_> = key.collect::<Option<_>>()?;
        let [from, to] = self.ends(partition);
        let has_na = |cut: &Vec<ScalarValue>| cut.iter().any(ScalarValue::is_null);
        if from.into_iter().chain(to).any(has_na) {
            return None;
        }
        let from = from.map(|cut| not_before(&key, cut));
        let filters = from.into_iter().chain(to.map(|cut| before(&key, cut)));
        // The rows are cut off here too, so a source that does not take the filter is no error.
        let given = source.try_pushdown_filters(filters.collect(), &ConfigOptions::default());
        let files =
            FileScanConfigBuilder::from(files.clone()).with_source(given.ok()?.updated_node?);
        Some(DataSourceExec::from_data_source(files.build()))
    }

    /// The rows of a batch that are in the range of a partition.
    fn within(&self, batch: &RecordBatch, partition: usize) -> Result<Range<usize>> {
        let key: Vec<&ArrayRef> = self.key.iter().map(|&i| batch.column(i)).collect();
        // The rows are in order, so those before a cut are the first ones.
        let before = |cut: &[ScalarValue]| -> Result<usize> {
            let columns = key.iter().zip(cut).map(|(column, value)| {
                let value = value.to_array()?;
                Ok(make_comparator(column.as_ref(), value.as_ref(), KEY_ORDER)?)
            });
            let columns = columns.collect::<Result<Vec<DynComparator>>>()?;
            let is_before = |row: usize| {
                let order = columns.iter().map(|compare| compare(row, 0));
                order
                    .fold(std::cmp::Ordering::Equal, std::cmp::Ordering::then)
                    .is_lt()
            };
            let (mut low, mut high) = (0, batch.num_rows());
            while low < high {
                let middle = usize::midpoint(low, high);
                if is_before(middle) {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }
            Ok(low)
        };
        let [from, to] = self.ends(partition);
        let start = from.map_or(Ok(0), |cut| before(cut))?;
        let end = to.map_or(Ok(batch.num_rows()), |cut| before(cut))?;
        Ok(start..end)
    }
}

fn binary(
    a: Arc<dyn PhysicalExpr>,
    op: Operator,
    b: Arc<dyn PhysicalExpr>,
) -> Arc<dyn PhysicalExpr> {
    Arc::new(BinaryExpr::new(a, op, b))
}

/// Whether a key is before a cut. `NA` is before nothing.
fn before(key: &[Arc<dyn PhysicalExpr>], cut: &[ScalarValue]) -> Arc<dyn PhysicalExpr> {
    let (field, at) = (&key[0], lit(cut[0].clone()));
    let is_less = binary(Arc::clone(field), Operator::Lt, Arc::clone(&at));
    if cut.len() == 1 {
        return is_less;
    }
    let is_same = binary(Arc::clone(field), Operator::Eq, at);
    let rest = before(&key[1..], &cut[1..]);
    let rest = binary(is_same, Operator::And, rest);
    binary(is_less, Operator::Or, rest)
}

/// Whether a key is at a cut or after it. `NA` is after everything.
fn not_before(key: &[Arc<dyn PhysicalExpr>], cut: &[ScalarValue]) -> Arc<dyn PhysicalExpr> {
    let (field, at) = (&key[0], lit(cut[0].clone()));
    let is_na: Arc<dyn PhysicalExpr> = Arc::new(IsNullExpr::new(Arc::clone(field)));
    if cut.len() == 1 {
        let is_from = binary(Arc::clone(field), Operator::GtEq, at);
        return binary(is_from, Operator::Or, is_na);
    }
    let is_more = binary(Arc::clone(field), Operator::Gt, Arc::clone(&at));
    let is_same = binary(Arc::clone(field), Operator::Eq, at);
    let rest = not_before(&key[1..], &cut[1..]);
    let rest = binary(is_same, Operator::And, rest);
    binary(binary(is_more, Operator::Or, is_na), Operator::Or, rest)
}

impl DisplayAs for RangesExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let schema = self.input.schema();
        let length = self.cuts.first().map_or(self.key.len(), Vec::len);
        let key = self.key[..length]
            .iter()
            .map(|&i| schema.field(i).name().as_str());
        let key = key.collect::<Vec<_>>().join(", ");
        write!(f, "RangesExec: {} of {key}", self.cuts.len() + 1)?;
        match self.rows_in_a_batch {
            Some(rows) => write!(f, ", {rows} rows in a batch"),
            None => Ok(()),
        }
    }
}

impl ExecutionPlan for RangesExec {
    fn name(&self) -> &'static str {
        "RangesExec"
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

    fn maintains_input_order(&self) -> Vec<bool> {
        vec![true]
    }

    /// Its partitions are not any that an exchange makes.
    fn benefits_from_input_partitioning(&self) -> Vec<bool> {
        vec![false]
    }

    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![&self.input]
    }

    fn apply_expressions(
        &self,
        _: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }

    fn replace_children(
        self: Arc<Self>,
        mut children: Vec<Arc<dyn ExecutionPlan>>,
        _: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let input = children.swap_remove(0);
        let ranges = RangesExec::try_new(input, self.key.clone(), self.cuts.clone())?;
        Ok(Arc::new(ranges.with_rows_in_a_batch(self.rows_in_a_batch)))
    }

    fn with_new_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.replace_children(
            children,
            ReplaceChildrenOptions::new(ChildrenPropertiesMode::Recompute),
        )
    }

    /// A filter drops the same rows before the others are cut off.
    fn gather_filters_for_pushdown(
        &self,
        _: FilterPushdownPhase,
        filters: Vec<Arc<dyn PhysicalExpr>>,
        _: &ConfigOptions,
    ) -> Result<FilterDescription> {
        FilterDescription::from_children(filters, &self.children())
    }

    fn execute(
        &self,
        partition: usize,
        context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        let input = self.scan_of(partition);
        let input = input.unwrap_or_else(|| Arc::clone(&self.input));
        let context = match self.rows_in_a_batch {
            Some(rows) => with_batch_size(&context, rows),
            None => context,
        };
        let rows = input.execute(partition, context)?;
        let ranges = Arc::new(self.clone());
        let within = stream::try_unfold((rows, false), move |(mut rows, is_past)| {
            let ranges = Arc::clone(&ranges);
            async move {
                // The rows after a cut are all of the next ranges, so they are not read.
                if is_past {
                    return Ok(None);
                }
                let Some(batch) = rows.try_next().await? else {
                    return Ok(None);
                };
                let kept = ranges.within(&batch, partition)?;
                let is_past = kept.end < batch.num_rows();
                let batch = batch.slice(kept.start, kept.len());
                Ok(Some((batch, (rows, is_past))))
            }
        });
        let within = within.try_filter(|batch| future::ready(batch.num_rows() > 0));
        let schema = self.schema();
        Ok(Box::pin(RecordBatchStreamAdapter::new(schema, within)))
    }
}

/// The same context, but for the rows in a batch.
pub(super) fn with_batch_size(context: &TaskContext, rows: usize) -> Arc<TaskContext> {
    Arc::new(TaskContext::new(
        context.task_id(),
        context.session_id(),
        context.session_config().clone().with_batch_size(rows),
        context.scalar_functions().clone(),
        context.higher_order_functions().clone(),
        context.aggregate_functions().clone(),
        context.window_functions().clone(),
        context.runtime_env(),
    ))
}

/// One side of a join, whose scan has this many rows in a batch unless some of them are lists. The plan has
/// fewer if the rows of the other side are wide, and would read a long table in as small pieces.
fn read_in_batches_of(
    rows: usize,
    side: &Arc<dyn ExecutionPlan>,
) -> Result<Arc<dyn ExecutionPlan>> {
    let schema = side.schema();
    let mut types = schema.fields().iter().map(|field| field.data_type());
    if types.any(|ty| matches!(ty, DataType::List(_))) {
        return Ok(Arc::clone(side));
    }
    if let Some(ranges) = side.downcast_ref::<RangesExec>() {
        return Ok(Arc::new(ranges.clone().with_rows_in_a_batch(Some(rows))));
    }
    let children = side.children();
    let [input] = children[..] else {
        return Ok(Arc::clone(side));
    };
    let input = read_in_batches_of(rows, input)?;
    let change = ReplaceChildrenOptions::new(ChildrenPropertiesMode::Recompute);
    Arc::clone(side).replace_children(vec![input], change)
}

/// The least value of a type that a key can have.
fn least(ty: &DataType) -> Option<ScalarValue> {
    match ty {
        DataType::Boolean => Some(ScalarValue::Boolean(Some(false))),
        DataType::Int32 => Some(ScalarValue::Int32(Some(i32::MIN))),
        DataType::Int64 => Some(ScalarValue::Int64(Some(i64::MIN))),
        DataType::Utf8 => Some(ScalarValue::Utf8(Some(String::new()))),
        _ => None,
    }
}

/// The same partitions of a plan, as ranges of a longer key that it is in the order of. Rows are at the
/// cut `5` or after it exactly if they are at `5, ""` or after it.
fn with_longer_key(
    plan: &Arc<dyn ExecutionPlan>,
    key: &[Arc<dyn PhysicalExpr>],
) -> Result<Option<RangesExec>> {
    let Partitioning::Range(ranges) = plan.output_partitioning() else {
        return Ok(None);
    };
    let of_cuts = ranges.ordering().iter();
    let is_start = of_cuts.len() < key.len()
        && of_cuts
            .zip(key)
            .all(|(one, field)| one.expr.eq(field) && one.options == KEY_ORDER);
    let columns = key.iter().map(|field| {
        let column = field.downcast_ref::<Column>()?.index();
        Some((column, least(plan.schema().field(column).data_type())?))
    });
    let Some(columns) = columns.collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    if !is_start || ranges.split_points().is_empty() {
        return Ok(None);
    }
    let (columns, least): (_, Vec<_>) = columns.into_iter().unzip();
    let cuts = ranges.split_points().iter().map(|cut| {
        let cut = cut.values();
        [cut, &least[cut.len()..]].concat()
    });
    let cuts = cuts.collect();
    RangesExec::try_new(Arc::clone(plan), columns, cuts).map(Some)
}

/// A join in the ranges of a longer key, as ranges of the key that its left input had them of.
fn as_they_were(
    join: &Arc<dyn ExecutionPlan>,
    left: &Arc<dyn ExecutionPlan>,
) -> Result<Option<Arc<dyn ExecutionPlan>>> {
    let partitionings = (join.output_partitioning(), left.output_partitioning());
    let (Partitioning::Range(longer), Partitioning::Range(before)) = partitionings else {
        return Ok(None);
    };
    let key = longer.ordering().iter().take(before.ordering().len());
    let key = key.map(|one| Some(one.expr.downcast_ref::<Column>()?.index()));
    let Some(key) = key.collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    let cuts = before.split_points().iter();
    let cuts = cuts.map(|cut| cut.values().to_vec()).collect();
    let ranges = RangesExec::try_new(Arc::clone(join), key, cuts)?;
    Ok(Some(Arc::new(ranges)))
}

/// Makes a join of two inputs that are in the order of its keys a merge join, in the ranges that they
/// have. It has to run before the rules that place sorts and exchanges.
///
/// DataFusion joins two inputs in the ranges they have only if those are ranges of the whole key of the
/// join. So ranges of its first fields are written as such for the join, and as they were after it.
///
/// DataFusion plans a merge join for rows whose missing keys are first, whatever order its inputs have,
/// and then sorts both. In a session with one partition it plans a hash join, and holds one side in
/// memory.
///
/// A side without lists is read with the rows in a batch that DataFusion has for it, and not the few that the
/// plan has because of the lists of the other side.
#[derive(Debug)]
pub struct MergeSorted {
    pub rows_in_a_batch: usize,
}

impl PhysicalOptimizerRule for MergeSorted {
    fn optimize(
        &self,
        plan: Arc<dyn ExecutionPlan>,
        _: &ConfigOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        plan.transform_up(|plan| {
            let (left, right, on, filter, join_type, nulls, projection) =
                if let Some(join) = plan.downcast_ref::<SortMergeJoinExec>() {
                    let nulls = join.null_equality();
                    let filter = join.filter().clone();
                    let projection = join.projection.clone();
                    let (left, right, on) = (join.left(), join.right(), join.on());
                    (left, right, on, filter, join.join_type(), nulls, projection)
                } else if let Some(join) = plan.downcast_ref::<HashJoinExec>()
                    && !join.null_aware
                {
                    let nulls = join.null_equality();
                    let filter = join.filter().cloned();
                    let projection = join.projection.as_ref().map(|columns| columns.to_vec());
                    let (left, right, on) = (join.left(), join.right(), join.on());
                    (
                        left,
                        right,
                        on,
                        filter,
                        *join.join_type(),
                        nulls,
                        projection,
                    )
                } else {
                    return Ok(Transformed::no(plan));
                };
            let sorted = |input: &Arc<dyn ExecutionPlan>, key: Vec<Arc<dyn PhysicalExpr>>| {
                let Some(order) = in_key_order(key) else {
                    return Ok(false);
                };
                input.equivalence_properties().ordering_satisfy(order)
            };
            let (of_left, of_right): (Vec<_>, Vec<_>) = on.iter().cloned().unzip();
            if !sorted(left, of_left.clone())? || !sorted(right, of_right.clone())? {
                return Ok(Transformed::no(plan));
            }
            let in_batches = |side| read_in_batches_of(self.rows_in_a_batch, side);
            let (left, right) = (&in_batches(left)?, &in_batches(right)?);
            let longer = with_longer_key(left, &of_left)?.zip(with_longer_key(right, &of_right)?);
            // Ranges that are not the same ones are left to DataFusion, which moves the rows.
            let longer = longer.filter(|(left, right)| left.cuts == right.cuts);
            let (new_left, new_right) = match &longer {
                Some((left, right)) => (Arc::new(left.clone()) as _, Arc::new(right.clone()) as _),
                None => (Arc::clone(left), Arc::clone(right)),
            };
            let join = SortMergeJoinExec::try_new(
                new_left,
                new_right,
                on.to_vec(),
                filter,
                join_type,
                vec![KEY_ORDER; on.len()],
                nulls,
            )?;
            let join: Arc<dyn ExecutionPlan> = Arc::new(join.with_projection(projection)?);
            let join = match longer {
                Some(_) => as_they_were(&join, left)?.unwrap_or(join),
                None => join,
            };
            Ok(Transformed::yes(join))
        })
        .data()
    }

    fn name(&self) -> &'static str {
        "merge_sorted"
    }

    fn schema_check(&self) -> bool {
        true
    }
}
