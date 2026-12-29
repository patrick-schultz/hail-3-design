//! The translation from scheduled frames to DataFusion logical plans. It makes no choices.
//!
//! Each frame becomes one relation, whose columns are those of its layout. A small materialized
//! frame is a value in the plans that read it, as an uncorrelated scalar subquery.
//!
//! A Lookup in a subscript is a left join on the key, and a group on the left is an aggregate by the key.
//!
//! Several branches that send to tiles are an ordered union with the frame they extend, and an aggregate
//! that makes a tile for each of its rows. A branch reads lists of calls or of runs. A subscript through a list of
//! the frame is a join with the row that has that list, and then a search in it for the places of each call or
//! run of an input row.
//!
//! A frame that is stored as tiles is a plan that writes them, and its readers scan where they are. A product
//! of two such frames, which has boxes, is an aggregate over a table of the pairs of tiles that it multiplies.
//! Its partitions are the boxes. The number of a block is a column of that table, so a weight that reads only
//! those is a filter of it.
//!
//! An `if` between two reads of one frame, by the order of two blocks, sends each row of the frame to where it
//! is read. That is an [`Expand`], which runs the frame once.
//!
//! Two relations that are read at the same variables are joined by them. If a list has only some places, the
//! loop goes over those, and the lists that have every place are read where the numbers next to them say. If
//! they are runs, the measure of each is its weight. What is reduced to a list of a strip is an ordered union
//! with the frame that has the strip's lists.
//!
//! The runs of some intervals are a value. Runs that send something to those that they meet are opened, so that
//! there is a row for each two that meet, and an aggregate follows.
//!
//! A form that is not built is an error that names the frame. Not built yet: other joins; runs that stay in lists,
//! but for tiles and to reduce them; lists with only some places
//! next to others, or where rows of the strip were filtered; a reduction that keeps every row of a top-level
//! variable; two nested variables, but for a `dot` and a map of its results; giving the scan the places of a
//! gather. That is a projection after it, which DataFusion moves into a Parquet scan but still runs on whole
//! lists.

use std::collections::HashMap;
use std::sync::Arc;

use arrow::datatypes::{Field, Schema};
use datafusion::catalog::TableProvider;
use datafusion::common::{DataFusionError, JoinType, ScalarValue};
use datafusion::datasource::provider_as_source;
use datafusion::functions_aggregate::expr_fn::first_value;
use datafusion::functions_nested::expr_fn::array_repeat;
use datafusion::functions_window::expr_fn::row_number;
use datafusion::logical_expr::{
    Expr as DfExpr, ExprFunctionExt, LogicalPlan, LogicalPlanBuilder, Subquery, cast, lit,
};
use hail_core::aggregators::{at, over, resolve, scatter, tile_of_dot, tile_of_first};
use hail_core::expr::{FieldRef, TypedExpr, TypedKind};
use hail_core::frames::{
    Dimension, FieldType, FrameError, Lookup, Measure, Places, ReadPart, ReadStrips, Scheduled,
    ScheduledAction, ScheduledBody, ScheduledField, ScheduledInput, ScheduledKind, ScheduledOutput,
    ScheduledStatement, ScheduledSubscript, Subscript, THIS, Target, Term, Tiles,
};
use hail_core::functions::lists::{
    element, places_of, search, searchsorted, shared, take_place, take_places, transposed,
    unshared, zip_map,
};
use hail_core::functions::runs::{RUNS_OF, intersect, part, runs_of};
use hail_core::functions::{if_else, literal};
use hail_core::layout::{
    COORDINATE, Coord, Layout, Level, Rows, Stored, index_values, key_column, schema,
};
use hail_core::types::{HailType, Name, Value};

use crate::df_ext::{
    Expand, InTasks, Materialized, OrderedUnion, Sends, StoreTiles, StoredTiles, TILE_OF_DOT,
    TILE_OF_FIRST, TilePairs, aggregate_udf,
};
use crate::primitives::{
    Call, Nested, Read, Scope, column, in_order, int, length, pack, places, project, unnest,
};

/// Where stored frames come from.
pub trait Source {
    /// The relation of a read: its top-level coordinates, sorted, and every place of its fields.
    fn scan(&self, frame: &Scheduled) -> Result<LogicalPlan, DataFusionError>;

    /// How many places a list has on average, in a read whose lists have only some.
    fn length(&self, read: &ReadStrips) -> usize;
}

#[derive(Debug, thiserror::Error)]
pub enum LowerError {
    #[error("{frame}: {form} is not built yet")]
    NotBuilt { frame: String, form: &'static str },
    #[error("{frame} has the columns {found}, and not {expected}")]
    WrongColumns {
        frame: String,
        found: String,
        expected: String,
    },
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error(transparent)]
    DataFusion(#[from] DataFusionError),
}

/// The plans of an action.
#[derive(Debug)]
pub struct Lowered {
    /// The materialized frames, each after those it reads, and what to fill with what its plan gives.
    pub materialized: Vec<(Step, Filled)>,
    pub action: Step,
    /// The layout of the action's result.
    pub layout: Layout,
}

/// Where the readers of a materialized frame find it.
#[derive(Clone, Debug)]
pub enum Filled {
    /// Its rows are what the plan gives.
    Rows(Arc<Materialized>),
    /// The plan stores them, and says where.
    Tiles(Arc<StoredTiles>),
}

/// A plan that is run by itself.
#[derive(Debug)]
pub struct Step {
    pub plan: LogicalPlan,
    /// The number of entries on a stored row that it reads, or 1 if it reads none.
    pub width: usize,
}

pub fn lower(action: &ScheduledAction, source: &dyn Source) -> Result<Lowered, LowerError> {
    action.check()?;
    let mut lowering = Lowering {
        source,
        relations: HashMap::new(),
        lengths: Vec::new(),
        materialized: Vec::new(),
        tiles: HashMap::new(),
    };
    for frame in action.frames() {
        lowering.frame(frame)?;
    }
    let ScheduledAction::Collect(frame) = action;
    check_every_row(frame)?;
    if frame
        .fields()
        .iter()
        .any(|field| field.value_type().is_none())
    {
        return Err(not_built(frame, "returning an index field"));
    }
    let order = in_order(coordinates(frame));
    let mut plan = LogicalPlanBuilder::from(lowering.relations[frame].clone());
    if !order.is_empty() {
        plan = plan.sort(order)?;
    }
    Ok(Lowered {
        materialized: lowering.materialized,
        action: Step {
            plan: plan.build()?,
            width: width(frame, source),
        },
        layout: frame.layout(),
    })
}

/// A frame that has every row, and every place in its lists, for a reader that does not ask which are missing.
fn check_every_row(frame: &Scheduled) -> Result<(), LowerError> {
    let layout = frame.layout();
    if !layout.sparse().is_empty() {
        return Err(not_built(frame, "reading lists that have only some places"));
    }
    if layout.rows == Rows::Some {
        return Err(not_built(frame, "reading rows that can be missing"));
    }
    match frame.kind() {
        ScheduledKind::Blocks(_) => Err(not_built(frame, "the numbers of blocks as rows")),
        _ => Ok(()),
    }
}

fn not_built(frame: &Scheduled, form: &'static str) -> LowerError {
    LowerError::NotBuilt {
        frame: frame.to_string(),
        form,
    }
}

/// The most entries that a row has in the plan of a frame: the places that a stored list has, which is an average
/// if they do not all have the same, or the cells of a tile of a product.
fn width(frame: &Scheduled, source: &dyn Source) -> usize {
    if let ScheduledKind::Strips(read) = frame.kind()
        && !read.layout.sparse().is_empty()
    {
        return source.length(read);
    }
    let of_inputs = frame.inputs().into_iter();
    let of_inputs = of_inputs
        .filter(|input| !input.is_materialized())
        .map(|input| width(input, source));
    let read = match frame.kind() {
        ScheduledKind::Read { parts, .. } => &parts[..],
        _ => &[],
    };
    let nested = read.iter().flat_map(|part| &part.nested);
    let stored = nested.map(|(_, places)| places.stored());
    let tiles = frame.boxes().map_or(vec![], |_| frame.inputs());
    let cells = tiles.into_iter().map(|input| match input.kind() {
        ScheduledKind::Tiles(tiles) => tiles.cols.saturating_mul(tiles.cols),
        _ => 1,
    });
    stored.chain(of_inputs).chain(cells).max().unwrap_or(1)
}

struct Lowering<'a> {
    source: &'a dyn Source,
    /// The relation of each frame, for each of its readers to use.
    relations: HashMap<&'a Scheduled, LogicalPlan>,
    /// The number of places of each dimension that is held in lists.
    lengths: Vec<(Dimension, DfExpr)>,
    materialized: Vec<(Step, Filled)>,
    /// The frames that are stored as tiles.
    tiles: HashMap<&'a Scheduled, Arc<StoredTiles>>,
}

impl<'a> Lowering<'a> {
    fn frame(&mut self, frame: &'a Scheduled) -> Result<(), LowerError> {
        // A statement says itself which of these it can read.
        if !matches!(frame.kind(), ScheduledKind::Statement(_)) {
            frame.inputs().into_iter().try_for_each(check_every_row)?;
        }
        let plan = match frame.kind() {
            // They are read where the blocks are.
            ScheduledKind::Blocks(_) | ScheduledKind::Points => return Ok(()),
            ScheduledKind::Read { parts, .. } => self.read(frame, parts)?,
            ScheduledKind::Strips(read) => {
                for top in frame.top() {
                    if let Some(count) = read.counts.get(&top.role) {
                        let flat = top.dimension.flat().clone();
                        self.lengths.push((flat, int(*count)));
                    }
                }
                self.source.scan(frame)?
            }
            ScheduledKind::Filter { of, keep, .. } => {
                let mut scope = Scope::default();
                for field in of.fields().iter().filter(|field| field.nested.is_empty()) {
                    let read = Read {
                        expr: stored(of, field),
                        over: None,
                    };
                    let name = FieldRef::new(THIS, &field.name);
                    scope.reads.insert(name, read);
                }
                let of = self.relations[of].clone();
                LogicalPlanBuilder::from(of)
                    .filter(scope.value(keep))?
                    .build()?
            }
            ScheduledKind::Sort { of, by, index } => {
                sorted(frame, of, self.relations[of].clone(), by, index)?
            }
            ScheduledKind::Tiles(tiles) => {
                let plan = self.tiles(frame, tiles)?;
                self.relations.insert(frame, plan);
                return Ok(());
            }
            ScheduledKind::Statement(statement) => Lines {
                lowering: self,
                frame,
                statement,
            }
            .plan()?,
        };
        if frame.tasks().is_some() && !frame.top().is_empty() {
            return Err(not_built(frame, "a number of tasks for more than one row"));
        }
        check_columns(frame, &plan)?;
        let plan = if frame.is_materialized() {
            self.materialize(frame, plan)?
        } else {
            plan
        };
        self.relations.insert(frame, plan);
        if frame.is_value() {
            for field in frame.fields() {
                if let [(role, dimension)] = &field.nested[..]
                    && frame.sparse(role).is_none()
                {
                    let list = self.value(frame, field)?;
                    self.lengths.push((dimension.clone(), length(list)));
                }
            }
        }
        Ok(())
    }

    /// The plan is run by itself, and the frame's readers scan what it gave.
    fn materialize(
        &mut self,
        frame: &Scheduled,
        plan: LogicalPlan,
    ) -> Result<LogicalPlan, LowerError> {
        let order = in_order(coordinates(frame));
        let plan = if order.is_empty() {
            plan
        } else {
            LogicalPlanBuilder::from(plan)
                .sort(order.clone())?
                .build()?
        };
        let table = Arc::new(Materialized::new(Arc::clone(plan.schema().inner()), order));
        self.run_first(frame, plan, Arc::clone(&table) as _, Filled::Rows(table))
    }

    /// The plan stores the tiles, and the frame's readers load them.
    fn tiles(&mut self, frame: &'a Scheduled, tiles: &Tiles) -> Result<LogicalPlan, LowerError> {
        let of = self.relations[&tiles.of].clone();
        let columns = tiles.fields.iter();
        let columns = columns.map(|name| (name.clone(), column(name))).collect();
        let plan = StoreTiles::try_new(project(of, columns)?, tiles.rows, tiles.cols)?;
        let table = Arc::new(StoredTiles::new(schema(&frame.layout()).into()));
        let filled = Filled::Tiles(Arc::clone(&table));
        self.tiles.insert(frame, Arc::clone(&table));
        self.run_first(frame, plan.into_plan(), table, filled)
    }

    /// A scan of what is filled once the plan has run.
    fn run_first(
        &mut self,
        frame: &Scheduled,
        plan: LogicalPlan,
        table: Arc<dyn TableProvider>,
        filled: Filled,
    ) -> Result<LogicalPlan, LowerError> {
        let name = format!("materialized_{}", self.materialized.len());
        let width = width(frame, self.source);
        self.materialized.push((Step { plan, width }, filled));
        let scan = LogicalPlanBuilder::scan(name, provider_as_source(table), None)?;
        Ok(scan.build()?)
    }

    fn read(&mut self, frame: &Scheduled, parts: &[ReadPart]) -> Result<LogicalPlan, LowerError> {
        let plan = self.source.scan(frame)?;
        let mut columns: Vec<(Name, DfExpr)> = frame
            .top()
            .iter()
            .map(|top| (top.role.clone(), column(&top.role)))
            .collect();
        let mut gathers = false;
        for part in parts {
            let mut by = None;
            for (role, held) in &part.nested {
                let count = match held {
                    Places::Every(count) => int(*count),
                    Places::At {
                        frame: small,
                        field,
                        ..
                    } => {
                        let field = small.field(field).expect("the type checker found it");
                        let kept = self.value(small, field)?;
                        by = Some(kept.clone());
                        length(kept)
                    }
                };
                let mut fields = frame.fields().iter().flat_map(|field| &field.nested);
                if let Some((_, dimension)) = fields.find(|(nested, _)| nested == role) {
                    self.lengths.push((dimension.clone(), count));
                }
            }
            if part.nested.len() > 1 {
                return Err(not_built(frame, "a read with two nested variables"));
            }
            gathers |= by.is_some();
            columns.extend(part.fields.iter().map(|name| {
                let list = column(name);
                let list = match &by {
                    Some(places) => take_places(list, places.clone()),
                    None => list,
                };
                (name.clone(), list)
            }));
        }
        Ok(if gathers {
            project(plan, columns)?
        } else {
            plan
        })
    }

    /// A field of a small frame, as a value in the plan that reads it.
    fn value(&self, frame: &Scheduled, field: &ScheduledField) -> Result<DfExpr, LowerError> {
        let column = vec![(field.name.clone(), column(&field.name))];
        let subquery = project(self.relations[frame].clone(), column)?;
        Ok(scalar(subquery))
    }
}

/// The value of a plan with one row and one column.
fn scalar(plan: LogicalPlan) -> DfExpr {
    DfExpr::ScalarSubquery(Subquery {
        subquery: Arc::new(plan),
        outer_ref_columns: vec![],
        spans: datafusion::common::Spans::new(),
    })
}

/// The columns that hold the coordinates of a relation.
fn coordinates(frame: &Scheduled) -> Vec<DfExpr> {
    let columns = frame.layout().coordinates().into_iter();
    columns.map(|(name, _)| column(&name)).collect()
}

/// The rows numbered in their new order. What reads them in that order is given it by the numbers.
fn sorted(
    frame: &Scheduled,
    of: &Scheduled,
    plan: LogicalPlan,
    by: &[Name],
    index: &Name,
) -> Result<LogicalPlan, LowerError> {
    let (new, old) = (&frame.top()[0].role, column(&of.top()[0].role));
    // `NA` is last, and ties keep the order they had.
    let order = by.iter().map(|name| column(name)).chain([old.clone()]);
    let order = order.map(|field| field.sort(true, false)).collect();
    let number = row_number().order_by(order).build()?;
    let plan = LogicalPlanBuilder::from(plan).window([number])?.build()?;
    let numbers = plan.schema().fields().last().expect("the window's");
    let number = cast(column(numbers.name()), COORDINATE.arrow()) - int(1);
    let mut columns = vec![(new.clone(), number)];
    let fields = frame.fields().iter();
    let fields = fields.filter(|field| field.stored == Stored::Column);
    columns.extend(fields.map(|field| {
        let value = if field.name == *index {
            old.clone()
        } else {
            stored(of, of.field(&field.name).expect("it carries every other"))
        };
        (field.name.clone(), value)
    }));
    Ok(project(plan, columns)?)
}

/// A field of a relation, as an expression over its columns.
fn stored(frame: &Scheduled, field: &ScheduledField) -> DfExpr {
    match &field.stored {
        Stored::Coordinate => {
            let top = frame.top().last();
            column(&top.expect("a field that is a coordinate").role)
        }
        Stored::Column => column(&field.name),
        Stored::InKey => column(&key_column(&frame.top()[0].role, &field.name)),
        Stored::Constant(value) => {
            let ty = field.value_type().unwrap_or(&COORDINATE);
            hail_core::functions::literal(ty, value)
        }
    }
}

fn check_columns(frame: &Scheduled, plan: &LogicalPlan) -> Result<(), LowerError> {
    let expected = schema(&frame.layout());
    let found = plan.schema().fields();
    let same = expected.fields().len() == found.len()
        && expected
            .fields()
            .iter()
            .zip(found)
            .all(|(a, b)| a.name() == b.name() && a.data_type().equals_datatype(b.data_type()));
    if same {
        return Ok(());
    }
    let list = |fields: &arrow::datatypes::Fields| {
        let fields = fields
            .iter()
            .map(|f| format!("{}: {}", f.name(), f.data_type()));
        fields.collect::<Vec<_>>().join(", ")
    };
    Err(LowerError::WrongColumns {
        frame: frame.to_string(),
        found: list(found),
        expected: list(expected.fields()),
    })
}

// The columns that a branch sends to a tile. No other column starts with a space.
const BLOCK: &str = " block";
const FROM: &str = " from";
const TO: &str = " to";
const LENGTH: &str = " rows";
const AT_COL: &str = " col";
/// The block of a list, and the list.
const LISTED: &str = " listed";
const PLACES: &str = " places";
/// What a function of runs gives.
const RUNS: &str = " runs";

const NOT_NUMBERED: &str = "adding to lists that do not number their places";

/// The column of an input that lists the coordinates of the places of a variable.
fn numbers_in(input: &ScheduledInput, var: &Name) -> Option<Name> {
    let layout = input.frame.layout();
    let mut listed = layout.listed().into_iter();
    let (role, _) = listed.find(|(role, level)| {
        matches!(level, Level::Numbered(_)) && input.var(role) == Some(var)
    })?;
    Some(role.clone())
}

/// The columns of a frame that are lists or on its rows, and not its coordinates.
fn lists_of(frame: &Scheduled) -> Vec<Name> {
    let layout = frame.layout();
    let places = layout.places().into_iter().map(|(name, _)| name);
    let fields = layout.fields.iter();
    let fields = fields.filter(|field| field.stored == Stored::Column);
    places
        .chain(fields.map(|field| field.name.clone()))
        .collect()
}

/// List `i` of the rows that the tiles are added to.
fn carried(i: usize) -> Name {
    format!(" list {i}").into()
}

/// A plan with the same columns as another, and `NA` for those that it does not have.
fn like(other: &LogicalPlan, plan: LogicalPlan) -> Result<LogicalPlan, DataFusionError> {
    let columns = other.schema().fields().iter().map(|field| {
        let name = Name::from(field.name().as_str());
        let is_there = plan.schema().index_of_column_by_name(None, &name).is_some();
        let none = || ScalarValue::try_new_null(field.data_type()).map(lit);
        Ok((name.clone(), if is_there { column(&name) } else { none()? }))
    });
    let columns = columns.collect::<Result<Vec<_>, DataFusionError>>()?;
    project(plan, columns)
}

/// What a branch sends to output `i`.
fn sent(i: usize) -> Name {
    format!(" value {i}").into()
}

/// Whether an input is the number of each block, which is read where the block is.
fn is_numbers(input: &ScheduledInput) -> bool {
    matches!(input.frame.kind(), ScheduledKind::Blocks(_))
}

/// That one block comes before another, or is the same if that is allowed. The blocks are variables of a
/// statement, or roles of a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Order {
    first: Name,
    then: Name,
    can_be_same: bool,
}

impl Order {
    /// The order of two variables that a condition says, by the numbers of their blocks.
    fn of(statement: &ScheduledStatement, condition: &TypedExpr) -> Option<Order> {
        let TypedKind::Apply(function, args) = condition.kind() else {
            return None;
        };
        let var = |number: &TypedExpr| {
            let TypedKind::Field(field) = number.kind() else {
                return None;
            };
            let input = statement.input(&field.input).ok()?;
            let role = &input.frame.top().first()?.role;
            is_numbers(input).then(|| input.var(role).cloned())?
        };
        let [first, then] = &args[..] else {
            return None;
        };
        let (first, then) = (var(first)?, var(then)?);
        let (first, then, can_be_same) = match function.name {
            "<=" => (first, then, true),
            "<" => (first, then, false),
            ">=" => (then, first, true),
            ">" => (then, first, false),
            _ => return None,
        };
        Some(Order {
            first,
            then,
            can_be_same,
        })
    }

    fn not(self) -> Order {
        Order {
            first: self.then,
            then: self.first,
            can_be_same: !self.can_be_same,
        }
    }

    fn renamed(&self, name: &dyn Fn(&Name) -> Option<Name>) -> Option<Order> {
        Some(Order {
            first: name(&self.first)?,
            then: name(&self.then)?,
            can_be_same: self.can_be_same,
        })
    }

    fn implies(&self, other: &Order) -> bool {
        (&self.first, &self.then) == (&other.first, &other.then)
            && (other.can_be_same || !self.can_be_same)
    }

    /// The same for the columns that have the blocks.
    fn expr(&self) -> DfExpr {
        let (first, then) = (column(&self.first), column(&self.then));
        if self.can_be_same {
            first.lt_eq(then)
        } else {
            first.lt(then)
        }
    }
}

/// The rows that a statement loops over.
struct Aligned<'l> {
    /// Those of the first of these, each next to the row of every other input that it is read with.
    relation: Option<&'l ScheduledInput>,
    /// The inputs whose columns were joined to it.
    joined: Vec<&'l ScheduledInput>,
    /// The variables that are columns: the role that each is in the relation, and the variable.
    from: Vec<(&'l Name, &'l Name)>,
    /// The variable that ranges over the places in the lists of an input, if they have only some.
    sparse: Option<Sparse<'l>>,
}

struct Sparse<'l> {
    var: &'l Name,
    /// The columns that have the places in the lists, or the ends of the runs, with the type of each.
    columns: Vec<(Name, HailType)>,
    /// Where a list of every place has the value for each of these. Nothing lists the points of runs.
    places: Option<DfExpr>,
}

/// The column that has [`Sparse::places`], if they had to be looked for.
const FOUND: &str = " found";

/// One statement, over the rows of at most one relation. Every other input is a value, or its rows are joined to
/// those.
struct Lines<'l, 'a> {
    lowering: &'l Lowering<'a>,
    frame: &'l Scheduled,
    statement: &'l ScheduledStatement,
}

impl<'l> Lines<'l, '_> {
    fn not_built(&self, form: &'static str) -> LowerError {
        not_built(self.frame, form)
    }

    fn plan(&self) -> Result<LogicalPlan, LowerError> {
        if let Some(sizes) = self.frame.boxes() {
            if self.is_measured() {
                return Err(self.not_built("boxes of what has a measure"));
            }
            return self.in_boxes(sizes);
        }
        let inputs = || self.statement.inputs.iter();
        if inputs().any(is_numbers) {
            return self.either();
        }
        if let [output] = &self.statement.outputs[..]
            && let ScheduledBody::Interval(lookup) = &output.body
        {
            return self.runs(output, lookup);
        }
        if let [(_, Target::Var(strip)), (interval, Target::Through(index))] =
            &self.statement.top[..]
        {
            return self.met(strip, interval, index);
        }
        let mut outputs = self.statement.outputs.iter();
        if outputs.any(|output| matches!(output.body, ScheduledBody::Branches(_))) {
            if self.is_measured() {
                return Err(self.not_built("several branches with a measure"));
            }
            return self.tiled();
        }
        let (rows, plan) = self.aligned()?;
        let plan = self.joined(plan, rows.relation)?;
        let (relation, from) = (rows.relation, &rows.from);
        if let Some(base) = &self.statement.extends
            && relation.is_none_or(|relation| relation.name != *base)
        {
            return self.scattered(plan, &rows);
        }
        // What opens lists or makes groups or lists of rows does not ask which are missing.
        let every_row = || {
            self.statement
                .inputs
                .iter()
                .try_for_each(|input| check_every_row(&input.frame))
        };
        if let [(role, Target::Flat { place, .. })] = &self.statement.top[..] {
            every_row()?;
            return self.out_of_blocks(plan, &rows, role, place);
        }
        let scope = self.scope(&rows)?;

        let top = self.statement.top.iter();
        let top = top.map(|(role, target)| Some((role, target.var()?)));
        let Some(top) = top.collect::<Option<Vec<(&Name, &Name)>>>() else {
            every_row()?;
            return self.grouped(plan, &rows, &scope);
        };
        let is_column = |var: &Name| from.iter().any(|(_, column)| *column == var);
        let is_top = |var: &Name| top.iter().any(|(_, top)| *top == var);
        let mut opened = top.iter().filter(|(_, var)| !is_column(var));
        let keeps_all = from.iter().all(|(_, var)| is_top(var));
        let order = || relation.map_or(vec![], |input| coordinates(&input.frame));
        match (opened.next(), opened.next(), keeps_all) {
            (None, _, true) => self.row_by_row(plan, &rows, &scope),
            (Some((role, var)), None, true) => {
                every_row()?;
                self.opened(plan, &rows, &scope, role, var)
            }
            (None, _, false) if self.statement.top.is_empty() => {
                self.reduced(plan, &rows, &scope, &order())
            }
            (None, _, false) if self.packs() => {
                every_row()?;
                self.packed(plan, &rows, &scope, &order())
            }
            // A row that nothing reached is missing from the groups.
            (None, _, false) if self.frame.layout().rows == Rows::Some => {
                self.reduced(plan, &rows, &scope, &order())
            }
            (None, _, false) => {
                Err(self.not_built("a reduction to every row of a top-level variable"))
            }
            _ => Err(self.not_built("moving two variables between brackets")),
        }
    }

    /// `⋈` and `⟕`: the rows of one input, with those of the others that are read at the same coordinates.
    /// The rows are those of the frame that the statement extends, unless it adds what is reduced from more.
    fn aligned(&self) -> Result<(Aligned<'l>, LogicalPlan), LowerError> {
        let inputs = self.statement.inputs.iter();
        let inputs = inputs.filter(|input| !input.frame.is_value() && input.lookup().is_none());
        let mut relations = Vec::new();
        for input in inputs {
            if is_numbers(input) {
                return Err(self.not_built("the numbers of blocks as rows"));
            }
            if input.frame.left_by().is_some() {
                return Err(self.not_built("reading rows that can be missing"));
            }
            let top = input.frame.top().iter().map(|top| {
                let var = input.var(&top.role);
                Ok((&top.role, var.ok_or_else(|| self.not_built("a join"))?))
            });
            let top = top.collect::<Result<Vec<(&Name, &Name)>, LowerError>>()?;
            if (1..top.len()).any(|i| top[..i].iter().any(|(_, var)| *var == top[i].1)) {
                return Err(self.not_built("reading a frame along its diagonal"));
            }
            relations.push((input, top));
        }
        let covers = |rows: &[(&Name, &Name)], other: &[(&Name, &Name)]| {
            let mut vars = other.iter();
            vars.all(|(_, var)| rows.iter().any(|(_, column)| column == var))
        };
        let is_base = |input: &ScheduledInput| self.statement.extends.as_ref() == Some(&input.name);
        let has_all = |(input, top): &&(&ScheduledInput, Vec<(&Name, &Name)>)| {
            !self.frame.is_optional(&input.name)
                && relations.iter().all(|(_, other)| covers(top, other))
        };
        let base = relations.iter().filter(|(input, _)| is_base(input));
        let relation = base.chain(&relations).find(has_all);
        let Some((relation, from)) = relation else {
            return match relations.is_empty() {
                true => {
                    let one = LogicalPlanBuilder::empty(true).build()?;
                    let rows = Aligned {
                        relation: None,
                        joined: vec![],
                        from: vec![],
                        sparse: None,
                    };
                    Ok((rows, one))
                }
                false
                    if relations
                        .iter()
                        .any(|(input, _)| self.frame.is_optional(&input.name)) =>
                {
                    Err(self.not_built("reading what is not stored, where nothing lists it"))
                }
                false => Err(self.not_built("a join")),
            };
        };
        let mut rows = Aligned {
            relation: Some(*relation),
            joined: vec![],
            from: from.clone(),
            sparse: None,
        };
        let mut plan = self.lowering.relations[&relation.frame].clone();
        for (input, top) in &relations {
            // The same rows can be read twice, with their lists at different places.
            if input.frame == relation.frame && top == from {
                continue;
            }
            let fields = input.frame.fields().iter();
            let fields = fields.filter(|field| field.stored == Stored::Column);
            let fields = fields.map(|field| {
                let list = column(&field.name);
                // A row is read by many, so its lists are not copied to each.
                let list = match (&field.nested[..], &field.ty) {
                    ([], _) => list,
                    ([_], FieldType::Value(ty)) => shared(list, &ty.arrow()),
                    ([_], FieldType::Index(ty)) => shared(list, &index_values(&ty.into).arrow()),
                    _ => return Err(self.not_built("a join with tiles")),
                };
                Ok((self.found(input, &field.name), list))
            });
            let mut columns = fields.collect::<Result<Vec<_>, LowerError>>()?;
            // DataFusion has to copy a shared list to say how long it is, so that is a column.
            let mut lists = input
                .frame
                .fields()
                .iter()
                .filter(|field| !field.nested.is_empty());
            for (role, ty) in input.frame.layout().places() {
                let list = shared(column(&role), &ty.arrow());
                columns.push((self.found(input, &role), list));
            }
            if let Some(list) = lists.next() {
                if lists.any(|other| other.nested != list.nested) {
                    return Err(self.not_built("a join with lists over two variables"));
                }
                // The numbers of the places are read anyway, and the list may not be.
                let mut numbers = list.nested.iter();
                let numbers = numbers.find(|(role, _)| input.frame.numbered(role).is_some());
                let list = numbers.map_or(&list.name, |(role, _)| role);
                columns.push((self.found(input, &LENGTH.into()), length(column(list))));
            }
            let (mut one, mut other) = (vec![], vec![]);
            for (at, (role, var)) in input.frame.top().iter().zip(top) {
                let (own, _) = from
                    .iter()
                    .find(|(_, column)| column == var)
                    .expect("it has all");
                if matches!(at.coord, Coord::Key(_) | Coord::Run) {
                    return Err(self.not_built("a join by a key"));
                }
                one.push(column(own));
                other.push(column(&self.found(input, role)));
                columns.push((self.found(input, role), column(role)));
            }
            let table = project(self.lowering.relations[&input.frame].clone(), columns)?;
            let kind = match self.frame.is_optional(&input.name) {
                true => JoinType::Left,
                false => JoinType::Inner,
            };
            plan = LogicalPlanBuilder::from(plan)
                .join_with_expr_keys(table, kind, (one, other), None)?
                .build()?;
            rows.joined.push(*input);
        }
        let plan = self.along_sparse(&mut rows, plan)?;
        Ok((rows, plan))
    }

    /// Which variable goes over lists that have only some places, and where those are in the lists that have all.
    fn along_sparse(
        &self,
        rows: &mut Aligned<'l>,
        plan: LogicalPlan,
    ) -> Result<LogicalPlan, LowerError> {
        const TWO: &str = "reading two sets of lists that have only some places";
        let mut found: Option<(&ScheduledInput, &Name, Coord, &ScheduledSubscript)> = None;
        for input in &self.statement.inputs {
            if input.lookup().is_some() || input.frame.is_value() {
                check_every_row(&input.frame)?;
                continue;
            }
            let layout = input.frame.layout();
            for (role, coord) in layout.sparse() {
                let Some((role, at)) = input.at.get_key_value(role) else {
                    continue;
                };
                let is_joined = rows.joined.iter().any(|other| other.name == input.name);
                let is_other = found.as_ref().is_some_and(|(_, _, _, other)| *other != at);
                if is_joined || is_other {
                    return Err(self.not_built(TWO));
                }
                found = Some((input, role, coord.clone(), at));
            }
        }
        let Some((_, role, coord, at)) = found else {
            return Ok(plan);
        };
        let var = match at {
            ScheduledSubscript::Var(var) => var,
            ScheduledSubscript::Through(_) => {
                let form = "reading lists that have only some places through an index field";
                return Err(self.not_built(form));
            }
            ScheduledSubscript::Lookup(_) => return Err(self.not_built("a join")),
        };
        if rows.from.iter().any(|(_, column)| *column == var) {
            return Err(self.not_built("one place of lists that have only some"));
        }
        // Only the places that are in these lists matter, so they are looked for in the numbers of the others, and
        // not the other way.
        let (places, plan) = match self.numbered(rows, var) {
            None => ((coord == Coord::Flat).then(|| column(role)), plan),
            Some((numbers, _)) => {
                let names = plan.schema().fields().iter();
                let names = names.map(|field| Name::from(field.name().as_str()));
                let mut columns: Vec<_> = names.map(|name| (name.clone(), column(&name))).collect();
                columns.push((FOUND.into(), places_of(numbers, column(role))));
                (Some(column(FOUND)), project(plan, columns)?)
            }
        };
        rows.sparse = Some(Sparse {
            var,
            columns: coord.columns(role),
            places,
        });
        Ok(plan)
    }

    /// The column that lists the coordinates of the places of a variable, if an input has one next to its lists,
    /// and whether it is shared.
    fn numbered(&self, rows: &Aligned, var: &Name) -> Option<(DfExpr, bool)> {
        self.statement.inputs.iter().find_map(|input| {
            let role = numbers_in(input, var)?;
            let is_joined = rows.joined.iter().any(|other| other.name == input.name);
            Some(match is_joined {
                true => (column(&self.found(input, &role)), true),
                false => (column(&role), false),
            })
        })
    }

    /// The same as a list to keep or to open.
    fn numbers(&self, rows: &Aligned, var: &Name) -> Option<DfExpr> {
        let (list, is_shared) = self.numbered(rows, var)?;
        Some(if is_shared { unshared(list) } else { list })
    }

    /// `if i[a] <= i[b] then H[a, b] else H[b, a]`. Each row of `H` is sent to where it is read:
    ///
    /// ```text
    /// Expand[(a, b, x) where a <= b; (b, a, transposed(x)) where a < b](H)
    /// ```
    ///
    /// So a row of `H` that no output reads can be missing.
    fn either(&self) -> Result<LogicalPlan, LowerError> {
        const NOT_A_CHOICE: &str =
            "what reads the number of a block, and is not a choice between two reads of one frame";
        let none = || self.not_built(NOT_A_CHOICE);
        // The condition, and what each output reads if it holds and if it does not.
        let mut order = None;
        let mut reads: Vec<[&FieldRef; 2]> = Vec::new();
        for output in &self.statement.outputs {
            let ([term], None) = (output.body.terms(), &output.aggregator) else {
                return Err(none());
            };
            let TypedKind::If(condition, there, otherwise) = term.args[0].kind() else {
                return Err(none());
            };
            let (TypedKind::Field(there), TypedKind::Field(otherwise)) =
                (there.kind(), otherwise.kind())
            else {
                return Err(none());
            };
            let found = Order::of(self.statement, condition).ok_or_else(none)?;
            if *order.get_or_insert_with(|| found.clone()) != found {
                return Err(none());
            }
            reads.push([there, otherwise]);
        }
        let ([[there, otherwise], ..], Some(order)) = (&reads[..], order) else {
            return Err(none());
        };
        let names = [&there.input, &otherwise.input];
        let is_one = |read: &[&FieldRef; 2]| read.map(|field| &field.input) == names;
        let sides = [
            self.statement.input(names[0])?,
            self.statement.input(names[1])?,
        ];
        let of = &sides[0].frame;
        let others = self.statement.inputs.iter();
        let mut others = others.filter(|input| !is_numbers(input) && !names.contains(&&input.name));
        if *of != sides[1].frame
            || self.statement.extends.is_some()
            || of.is_value()
            || others.next().is_some()
            || !reads.iter().all(is_one)
        {
            return Err(none());
        }
        let there = match (of.left_by(), of.kind()) {
            (Some(weight), ScheduledKind::Statement(statement)) => {
                let order = Order::of(statement, weight).ok_or_else(none)?;
                let role = |var: &Name| {
                    let mut top = statement.top.iter();
                    let found = top.find(|(_, target)| target.var() == Some(var));
                    found.map(|(role, _)| role.clone())
                };
                Some(order.renamed(&role).ok_or_else(none)?)
            }
            _ => None,
        };

        let mut branches = Vec::new();
        for (i, (input, order)) in sides
            .into_iter()
            .zip([order.clone(), order.not()])
            .enumerate()
        {
            // Every row is read at one place, so it is sent there.
            let role_at = |var: &Name| {
                let mut top = of.top().iter();
                let found = top.find(|top| input.var(&top.role) == Some(var));
                found.map(|top| top.role.clone())
            };
            let mut columns = Vec::new();
            for (role, target) in &self.statement.top {
                let from = target.var().and_then(role_at).ok_or_else(none)?;
                columns.push(column(&from).alias(role.as_ref()));
            }
            if columns.len() != of.top().len() {
                return Err(none());
            }
            for (output, read) in self.statement.outputs.iter().zip(&reads) {
                let field = self.statement.field(read[i])?;
                let at = field.nested.iter().map(|(role, _)| input.var(role));
                let at: Option<Vec<&Name>> = at.collect();
                let to: Vec<&Name> = output.nested.iter().map(|(_, var)| var).collect();
                let value = stored(of, field);
                let value = match (at.ok_or_else(none)?.as_slice(), &to[..]) {
                    (at, to) if at == to => value,
                    ([row, col], [to_row, to_col]) if [row, col] == [to_col, to_row] => {
                        transposed(value)
                    }
                    _ => return Err(none()),
                };
                columns.push(value.alias(output.name.as_ref()));
            }
            let order = order.renamed(&role_at).ok_or_else(none)?;
            if there.as_ref().is_some_and(|there| !order.implies(there)) {
                return Err(self.not_built("reading rows that can be missing"));
            }
            branches.push(Sends {
                only: order.expr(),
                columns,
            });
        }
        let of = self.lowering.relations[of].clone();
        Ok(Expand::try_new(of, branches)?.into_plan())
    }

    /// The products of the tiles of one frame with each other, one row for each two of a strip:
    ///
    /// ```text
    /// γ[cb, cb2; over(tile(dot))(x, y)](π[cb, cb2, x, y](TilePairs[st, cb, cb2]))
    /// ```
    ///
    /// A weight by the numbers of the blocks filters the pairs.
    fn in_boxes(&self, sizes: &[(Name, usize)]) -> Result<LogicalPlan, LowerError> {
        const NOT_A_PRODUCT: &str = "boxes of what is not a product of the tiles of one frame";
        let inputs = self.statement.inputs.iter();
        let (numbers, inputs): (Vec<_>, Vec<_>) = inputs.partition(|input| is_numbers(input));
        let inputs = inputs.into_iter();
        let (values, tiles): (Vec<_>, Vec<_>) = inputs.partition(|input| input.frame.is_value());
        let [one, other] = tiles[..] else {
            return Err(self.not_built(NOT_A_PRODUCT));
        };
        let stored = self.lowering.tiles.get(&one.frame);
        let stored = stored.filter(|_| one.frame == other.frame);
        let stored = stored.ok_or_else(|| self.not_built(NOT_A_PRODUCT))?;
        let var = |input: &'l ScheduledInput, i: usize| {
            let var = input.var(&input.frame.top()[i].role);
            var.ok_or_else(|| self.not_built(NOT_A_PRODUCT))
        };
        let (strip, blocks) = (var(one, 0)?, [var(one, 1)?, var(other, 1)?]);
        if var(other, 0)? != strip || blocks[0] == blocks[1] {
            return Err(self.not_built(NOT_A_PRODUCT));
        }

        // The other is read at the same one, since a strip has places for one variable.
        let row = one.frame.fields().first().map(|field| &field.nested[0].0);
        let row = row.and_then(|row| one.var(row));
        let row = row.ok_or_else(|| self.not_built(NOT_A_PRODUCT))?;

        let mut scope = Scope::default();
        let tiled = schema(&one.frame.layout());
        let (places, fields) = tiled.fields().split_at(2);
        // The blocks of each of the two that are multiplied.
        let [of_strip, of_block] = [0, 1].map(|i| one.frame.top()[i].role.clone());
        let of_blocks = [one, other].map(|input| self.found(input, &of_block));
        let places = [&places[0], &places[1], &places[1]].into_iter();
        let places = places.zip([&of_strip, &of_blocks[0], &of_blocks[1]]);
        let places = places.map(|(field, name)| field.as_ref().clone().with_name(name.as_ref()));
        let mut columns: Vec<Field> = places.collect();
        for input in [one, other] {
            for (field, stored) in input.frame.fields().iter().zip(fields) {
                let name = self.found(input, &field.name);
                columns.push(stored.as_ref().clone().with_name(name.as_ref()));
                let vars = [0, 1].map(|i| input.var(&field.nested[i].0).cloned());
                if let [Some(row), Some(col)] = vars {
                    let tile = (column(&name), [row, col]);
                    scope
                        .tiles
                        .insert(FieldRef::new(&input.name, &field.name), tile);
                }
            }
        }
        for input in values {
            for field in input
                .frame
                .fields()
                .iter()
                .filter(|field| field.nested.is_empty())
            {
                let read = Read {
                    expr: self.lowering.value(&input.frame, field)?,
                    over: None,
                };
                scope
                    .reads
                    .insert(FieldRef::new(&input.name, &field.name), read);
            }
        }

        let size = [blocks[0], blocks[1], strip].map(|var| {
            let mut sizes = sizes.iter();
            let (_, size) = sizes.find(|(sized, _)| sized == var).expect("each has one");
            *size
        });
        let pairs = TilePairs::new(Arc::clone(stored), Schema::new(columns).into(), size);
        let pairs = provider_as_source(Arc::new(pairs));
        let mut pairs = LogicalPlanBuilder::scan("pairs", pairs, None)?;
        if let Some(weight) = self.frame.left_by() {
            for input in numbers {
                let var = input.var(&input.frame.top()[0].role);
                let block = blocks.iter().position(|block| Some(*block) == var);
                let block = block.ok_or_else(|| self.not_built(NOT_A_PRODUCT))?;
                let read = Read {
                    expr: column(&of_blocks[block]),
                    over: None,
                };
                let field = &input.frame.fields()[0].name;
                scope.reads.insert(FieldRef::new(&input.name, field), read);
            }
            let is_read = |field: &FieldRef| scope.reads.contains_key(field);
            if !weight.fields_read().iter().all(is_read) {
                return Err(self.not_built("boxes with a weight that varies along the entries"));
            }
            pairs = pairs.filter(scope.value(weight))?;
        }

        let from = [
            (&of_strip, strip),
            (&of_blocks[0], blocks[0]),
            (&of_blocks[1], blocks[1]),
        ];
        let mut keys = self.coordinates(&from);
        if keys.len() < self.statement.top.len() || self.statement.extends.is_some() {
            return Err(self.not_built(NOT_A_PRODUCT));
        }
        let mut aggregates = Vec::new();
        let mut columns = Vec::new();
        for output in &self.statement.outputs {
            let ([(_, a), (_, b)], Some("dot"), ScheduledBody::Term(term)) = (
                &output.nested[..],
                output.aggregator.as_deref(),
                &output.body,
            ) else {
                return Err(self.not_built("boxes of an aggregate that is not a dot"));
            };
            let args = term.args.iter().zip([a, b]);
            let args = args.map(|(arg, col)| scope.tile(arg, [row, col]));
            let args: Option<Vec<DfExpr>> = args.collect();
            let is_filtered = self.frame.left_by().is_some();
            let args = args.filter(|_| term.weight.is_none() || is_filtered);
            let args = args.ok_or_else(|| {
                self.not_built("a dot whose arguments are not each computed from a tile")
            })?;
            let dot = aggregate_udf(format!("over({TILE_OF_DOT})"), over(tile_of_dot()), false);
            aggregates.push(dot.call(args).alias(output.name.as_ref()));
            columns.push((output.name.clone(), column(&output.name)));
        }
        let by = keys.iter().cloned();
        let by: Vec<_> = by.map(|(name, old)| old.alias(name.as_ref())).collect();
        for (name, column_of) in &mut keys {
            *column_of = column(name);
        }
        let products = pairs.aggregate(by, aggregates)?.build()?;
        keys.extend(columns);
        Ok(project(products, keys)?)
    }

    /// The column that a field of an input has next to those of the others. The input is told by its place,
    /// since its name is not in the text of a frame. No other column has a space in its name.
    fn found(&self, input: &ScheduledInput, field: &Name) -> Name {
        let mut inputs = self.statement.inputs.iter();
        let place = inputs.position(|other| other.name == input.name);
        format!("{} {field}", place.expect("it is an input")).into()
    }

    /// The runs of the genome that some intervals contain, with the interval of each. The intervals are the lists of
    /// a small frame.
    ///
    /// ```text
    /// π[p lo, p hi, x](π[runs = runs_of(starts, ends)](1 row))
    /// ```
    ///
    /// They can go past the ends of the genome, where nothing is stored that could meet them.
    fn runs(&self, output: &ScheduledOutput, lookup: &Lookup) -> Result<LogicalPlan, LowerError> {
        let keys = lookup.key.iter().map(|field| {
            let input = self.statement.input(&field.input)?;
            if !input.frame.is_value() {
                return Err(self.not_built("a lookup in intervals that are not a small frame"));
            }
            let field = self.statement.field(field)?;
            self.lowering.value(&input.frame, field)
        });
        let keys = keys.collect::<Result<Vec<_>, _>>()?;
        let ([starts, ends], [], [(var, _)]) =
            (&keys[..], &self.statement.top[..], &output.nested[..])
        else {
            return Err(self.not_built("runs on more than one row"));
        };
        let point = &lookup.at[0];
        let of = self.statement.input(&point.input)?;
        if !matches!(of.frame.kind(), ScheduledKind::Points)
            || self.frame.sparse(var) != Some(&Coord::Run)
        {
            return Err(self.not_built("a lookup in intervals of what is not every point"));
        }
        let one = LogicalPlanBuilder::empty(true).build()?;
        let runs = runs_of(starts.clone(), ends.clone());
        let runs = project(one, vec![(RUNS.into(), runs)])?;
        let ends = Coord::Run.columns(var).into_iter().map(|(name, _)| name);
        let names = ends.chain([output.name.clone()]);
        let columns = names
            .zip(RUNS_OF)
            .map(|(name, list)| (name, part(column(RUNS), list)));
        Ok(project(runs, columns.collect())?)
    }

    /// What the blocks of each strip give to the intervals that they meet, as a list along the samples:
    ///
    /// ```text
    /// met  = π[strip, col, met = intersect(p, G.p), …](B)
    /// rows = unnest(π[strip, col, met.lo, met.hi, x = take_places(G.x, met.other), y = take_places(y, met.place)](met))
    /// γ[strip, x; at(sum)(col, count, y, hi - lo)](rows)
    /// ```
    ///
    /// There is a row for each block and interval that meet. The rows stay in the order of their strip, so the
    /// intervals of a strip are done when it is.
    fn met(
        &self,
        strip: &Name,
        interval: &Name,
        index: &FieldRef,
    ) -> Result<LogicalPlan, LowerError> {
        const OTHERS: &str = "groups by an index field of what is not the runs of a small frame";
        let runs = self.statement.input(&index.input)?;
        let mut inputs = self.statement.inputs.iter();
        let blocks = inputs.find(|input| input.name != runs.name);
        let (Some(blocks), None) = (blocks, inputs.find(|input| input.name != runs.name)) else {
            return Err(self.not_built("groups by an index field with several inputs"));
        };
        // Where an input has its runs, and the variable that goes over them.
        let along = |input: &'l ScheduledInput| {
            let layout = input.frame.layout();
            let role = match &layout.sparse()[..] {
                [(role, Coord::Run)] => (*role).clone(),
                _ => return None,
            };
            let var = input.var(&role)?;
            Some((Coord::Run.columns(&role), var))
        };
        let (Some((of_runs, var)), Some((of_blocks, other)), true) =
            (along(runs), along(blocks), runs.frame.is_value())
        else {
            return Err(self.not_built(OTHERS));
        };
        let [of_strip, of_col] = blocks.frame.top() else {
            return Err(self.not_built(OTHERS));
        };
        let col = blocks.var(&of_col.role);
        if var != other || blocks.var(&of_strip.role) != Some(strip) {
            return Err(self.not_built(OTHERS));
        }
        let col = col.ok_or_else(|| self.not_built(OTHERS))?;

        let ends = |of: &[(Name, HailType)]| [of[0].0.clone(), of[1].0.clone()];
        let runs_at = |name: &Name| {
            let list = project(
                self.lowering.relations[&runs.frame].clone(),
                vec![(name.clone(), column(name))],
            )?;
            Ok::<_, LowerError>(scalar(list))
        };
        let [lo, hi] = ends(&of_runs);
        let met = intersect(
            ends(&of_blocks).map(|end| column(&end)),
            [runs_at(&lo)?, runs_at(&hi)?],
        );
        let kept = [
            (Name::from(BLOCK), column(&of_strip.role)),
            (AT_COL.into(), column(&of_col.role)),
        ];
        let mut with_met = kept.to_vec();
        with_met.push((RUNS.into(), met));
        let names = kept.map(|(name, _)| name);
        let same = names.map(|name| (name.clone(), column(&name)));
        let list = |name| part(column(RUNS), name);
        let mut opened = same.to_vec();
        opened.extend([
            (FROM.into(), list("lo")),
            (TO.into(), list("hi")),
            (
                PLACES.into(),
                take_places(runs_at(&index.field)?, list("other")),
            ),
        ]);
        let mut lists: Vec<Name> = [FROM, TO, PLACES].map(Name::from).to_vec();

        let mut scope = Scope::default();
        let terms = self.statement.outputs.iter();
        let terms = terms.flat_map(|output| output.body.terms());
        let read = terms.flat_map(|term| term.args.iter().chain(&term.weight));
        for name in read.flat_map(TypedExpr::fields_read) {
            if name.input != blocks.name || scope.reads.contains_key(&name) {
                if name.input == blocks.name {
                    continue;
                }
                return Err(self.not_built("what is sent to intervals from another input"));
            }
            let field = self.statement.field(&name)?;
            let found = self.found(blocks, &field.name);
            let expr = match (&field.stored, &field.nested[..]) {
                (Stored::Column, [_]) => {
                    with_met.push((found.clone(), column(&field.name)));
                    let taken = take_places(column(&found), list("place"));
                    opened.push((found.clone(), taken));
                    lists.push(found.clone());
                    column(&found)
                }
                (Stored::Constant(_), _) => stored(&blocks.frame, field),
                _ => return Err(self.not_built("sending what is not in runs to intervals")),
            };
            scope.reads.insert(name, Read { expr, over: None });
        }
        let rows = self.lowering.relations[&blocks.frame].clone();
        let rows = project(project(rows, with_met)?, opened)?;
        let rows = unnest(rows, &lists)?;

        let count = self.count(col)?;
        let mut aggregates = Vec::new();
        for output in &self.statement.outputs {
            let (Some(name), ScheduledBody::Term(term), [(_, kept)]) =
                (&output.aggregator, &output.body, &output.nested[..])
            else {
                return Err(self.not_built("sending to intervals with no list along the samples"));
            };
            if kept != col || term.measure.as_ref().map(Measure::var) != Some(var) {
                return Err(self.not_built("sending to intervals what has no measure"));
            }
            let types: Vec<HailType> = term.args.iter().map(|arg| arg.ty().clone()).collect();
            let leaf = resolve(name, &types).expect("the type checker found it");
            let mut args = vec![column(AT_COL), count.clone()];
            args.extend(term.args.iter().map(|arg| scope.value(arg)));
            args.push(scope.weight_of_run(term, [FROM, TO].map(column)));
            let aggregate = aggregate_udf(format!("at({name})"), at(leaf), true).call(args);
            aggregates.push(aggregate.alias(output.name.as_ref()));
        }
        let (role, _) = &self.statement.top[0];
        let keys = [
            column(BLOCK).alias(role.as_ref()),
            column(PLACES).alias(interval.as_ref()),
        ];
        Ok(LogicalPlanBuilder::from(rows)
            .aggregate(keys, aggregates)?
            .build()?)
    }

    /// `⟕`: the rows, with those of each input that a Lookup finds.
    fn joined(
        &self,
        rows: LogicalPlan,
        relation: Option<&ScheduledInput>,
    ) -> Result<LogicalPlan, LowerError> {
        let mut plan = rows;
        for input in &self.statement.inputs {
            let Some(Lookup { at, key }) = input.lookup() else {
                continue;
            };
            let asked = at.iter().map(|field| {
                let read = self.statement.field(field)?;
                match relation {
                    Some(rows) if rows.name == field.input && read.nested.is_empty() => {
                        Ok(stored(&rows.frame, read))
                    }
                    _ => Err(self.not_built("a lookup in a relation by what is not on the rows")),
                }
            });
            let asked = asked.collect::<Result<Vec<_>, LowerError>>()?;
            let fields = input.frame.fields().iter();
            let fields = fields.filter(|field| field.nested.is_empty());
            let fields =
                fields.map(|field| (self.found(input, &field.name), stored(&input.frame, field)));
            let table = self.lowering.relations[&input.frame].clone();
            let table = project(table, fields.collect())?;
            let key = key.iter().map(|field| {
                let field = self.statement.field(field)?;
                Ok(column(&self.found(input, &field.name)))
            });
            let key = key.collect::<Result<Vec<_>, LowerError>>()?;
            plan = LogicalPlanBuilder::from(plan)
                .join_with_expr_keys(table, JoinType::Left, (asked, key), None)?
                .build()?;
        }
        Ok(plan)
    }

    fn scope(&self, rows: &Aligned) -> Result<Scope, LowerError> {
        let mut scope = Scope::default();
        if let Some(sparse) = &rows.sparse {
            let var = || sparse.var.clone();
            let (list, _) = &sparse.columns[0];
            scope.lengths.insert(var(), length(column(list)));
            if let [(lo, point), (hi, _)] = &sparse.columns[..] {
                let ends = [lo, hi].map(|end| column(end));
                scope.runs.insert(var(), (ends, point.arrow()));
            }
        }
        for input in &self.statement.inputs {
            for field in input.frame.fields() {
                let name = FieldRef::new(&input.name, &field.name);
                if let [(row, _), (col, _)] = &field.nested[..] {
                    let (Some(row), Some(col), false) =
                        (input.var(row), input.var(col), input.frame.is_value())
                    else {
                        return Err(self.not_built("a tile that is not read at two variables"));
                    };
                    let is_column = |var: &Name| rows.from.iter().any(|(_, column)| *column == var);
                    if row == col || is_column(row) || is_column(col) {
                        return Err(self.not_built("a part of a tile"));
                    }
                    let tile = (stored(&input.frame, field), [row.clone(), col.clone()]);
                    scope.tiles.insert(name, tile);
                    continue;
                }
                let Some(read) = self.read(rows, input, field)? else {
                    continue;
                };
                // A list on the row says how long the lists over its variable are.
                if let Some(var) = &read.over {
                    let known = scope.lengths.entry(var.clone());
                    known.or_insert_with(|| {
                        let is_joined = rows.joined.iter().any(|other| other.name == input.name);
                        match is_joined {
                            // A list that can be missing was made as long as all are.
                            true if !self.frame.is_optional(&input.name) => {
                                column(&self.found(input, &LENGTH.into()))
                            }
                            _ => length(read.expr.clone()),
                        }
                    });
                }
                scope.reads.insert(name, read);
            }
        }
        Ok(scope)
    }

    /// A field of an input at its subscripts. `None` if the statement cannot read it, since it has
    /// none for the field's list.
    fn read(
        &self,
        rows: &Aligned,
        input: &ScheduledInput,
        field: &ScheduledField,
    ) -> Result<Option<Read>, LowerError> {
        let expr = if input.frame.is_value() {
            self.lowering.value(&input.frame, field)?
        } else if input.lookup().is_some() {
            if !field.nested.is_empty() {
                return Ok(None);
            }
            column(&self.found(input, &field.name))
        } else if rows.joined.iter().any(|joined| joined.name == input.name) {
            self.of_joined(input, field)?
        } else {
            stored(&input.frame, field)
        };
        let role = match &field.nested[..] {
            [] => return Ok(Some(Read { expr, over: None })),
            [(role, _)] => role,
            _ => return Err(self.not_built("a field with three nested variables")),
        };
        let subscript = input.at.get(role);
        if let Some(sparse) = &rows.sparse {
            if subscript.is_some() && input.frame.sparse(role).is_some() {
                let is_list = field.stored == Stored::Column;
                let over = is_list.then(|| sparse.var.clone());
                return Ok(Some(Read { expr, over }));
            }
            if matches!(subscript, Some(ScheduledSubscript::Var(var)) if var == sparse.var) {
                let places = sparse.places.clone();
                let places = places.ok_or_else(|| self.not_built("a list along runs"))?;
                return Ok(Some(Read {
                    expr: take_places(expr, places),
                    over: Some(sparse.var.clone()),
                }));
            }
        }
        // Only a gather takes shared lists.
        let is_joined = rows.joined.iter().any(|joined| joined.name == input.name);
        let is_shared = is_joined && !self.frame.is_optional(&input.name);
        let plain = |list: DfExpr| if is_shared { unshared(list) } else { list };
        Ok(match subscript {
            None | Some(ScheduledSubscript::Lookup(_)) => None,
            Some(ScheduledSubscript::Var(var)) => {
                let expr = plain(expr);
                let mut columns = rows.from.iter();
                Some(match columns.find(|(_, column)| *column == var) {
                    Some((role, _)) => Read {
                        expr: take_place(expr, column(role)),
                        over: None,
                    },
                    None => Read {
                        expr,
                        over: Some(var.clone()),
                    },
                })
            }
            // It holds the numbers, and not where in the list they are.
            Some(ScheduledSubscript::Through(_)) if input.frame.numbered(role).is_some() => {
                let form = "reading lists that number their places through an index field";
                return Err(self.not_built(form));
            }
            Some(ScheduledSubscript::Through(index)) => {
                let through = self.statement.input(&index.input)?;
                let places = self.read(rows, through, self.statement.field(index)?)?;
                places.map(|places| Read {
                    expr: match places.over {
                        Some(_) => take_places(expr, places.expr),
                        None => take_place(plain(expr), places.expr),
                    },
                    over: places.over,
                })
            }
        })
    }

    /// A field of an input that was joined to the rows. Where an optional one has no row it reads as its fill.
    fn of_joined(
        &self,
        input: &ScheduledInput,
        field: &ScheduledField,
    ) -> Result<DfExpr, LowerError> {
        let role = &input.frame.top().last().expect("it has a coordinate").role;
        let coordinate = column(&self.found(input, role));
        let value = match &field.stored {
            Stored::Column => column(&self.found(input, &field.name)),
            Stored::Coordinate => coordinate.clone(),
            Stored::Constant(_) => stored(&input.frame, field),
            Stored::InKey => return Err(self.not_built("a join by a key")),
        };
        if !self.frame.is_optional(&input.name) {
            return Ok(value);
        }
        let (Some(fill), Some(ty)) = (input.frame.fill(&field.name), field.value_type()) else {
            return Err(self.not_built("an index field of a row that can be missing"));
        };
        let fill = literal(ty, fill);
        let (value, fill) = match &field.nested[..] {
            [] => (value, fill),
            // A row that is missing does not say how long its lists are.
            [(role, _)] => {
                let var = input.var(role).ok_or_else(|| {
                    self.not_built("a gather from a list of a row that can be missing")
                })?;
                (unshared(value), array_repeat(fill, self.count(var)?))
            }
            _ => return Err(self.not_built("a join with tiles")),
        };
        Ok(if_else(coordinate.is_not_null(), value, fill))
    }

    /// `π`: a search for some values in the lists of a small frame's key.
    fn lookup(
        &self,
        lookup: &Lookup,
        scope: &Scope,
        along: Option<&Name>,
    ) -> Result<DfExpr, LowerError> {
        let keys = lookup.key.iter().map(|field| {
            let input = self.statement.input(&field.input)?;
            if !input.frame.is_value() {
                return Err(self.not_built("a lookup in what is not a small frame"));
            }
            self.lowering
                .value(&input.frame, self.statement.field(field)?)
        });
        let keys = keys.collect::<Result<_, _>>()?;
        let types = lookup.at.iter().map(|field| {
            let ty = self.statement.field(field)?.value_type();
            Ok((field, ty.expect("the type checker found a value").arrow()))
        });
        let at = types.collect::<Result<Vec<_>, LowerError>>()?;
        Ok(scope.apply(&at, along, |values| search(keys, values)))
    }

    /// An output that no aggregator combines, along a nested variable or with one value on each row.
    fn assigned(
        &self,
        output: &ScheduledOutput,
        rows: &Aligned,
        scope: &Scope,
        along: Option<&Name>,
    ) -> Result<DfExpr, LowerError> {
        let of_row = |expr: DfExpr| match along {
            None => expr,
            Some(var) => {
                let count = scope.lengths[var].clone();
                array_repeat(expr, count)
            }
        };
        match &output.body {
            ScheduledBody::Lookup(lookup) => {
                let is_list = |field| scope.reads[field].over.is_some();
                if lookup.at.iter().any(is_list) {
                    return self.lookup(lookup, scope, along);
                }
                Ok(of_row(self.lookup(lookup, scope, None)?))
            }
            ScheduledBody::Term(term) => Ok(match along {
                Some(var) => scope.list(&term.args[0], var),
                None => scope.value(&term.args[0]),
            }),
            // A coordinate of a continuous dimension is its locus. One outside of the domain has no
            // point, and nothing is stored there.
            ScheduledBody::Point(field, _) => Ok(of_row(scope.reads[field].expr.clone())),
            ScheduledBody::Branches(_) => Err(self.not_built("several branches with no tile")),
            ScheduledBody::Interval(_) => {
                Err(self.not_built("a lookup in intervals next to other fields"))
            }
            ScheduledBody::Index(Subscript::Through(field)) => {
                let read = &scope.reads[field];
                Ok(if read.over.is_some() {
                    read.expr.clone()
                } else {
                    of_row(read.expr.clone())
                })
            }
            ScheduledBody::Index(Subscript::Var(var)) => {
                match rows.from.iter().find(|(_, column)| *column == var) {
                    Some((role, _)) => Ok(of_row(column(role))),
                    None if rows.sparse.as_ref().is_some_and(|sparse| sparse.var == var) => {
                        Err(self.not_built("the coordinates of lists that have only some places"))
                    }
                    None if along == Some(var) => Ok(self
                        .numbers(rows, var)
                        .unwrap_or_else(|| places(scope.lengths[var].clone()))),
                    None => Err(self.not_built("the coordinates of a variable that is reduced")),
                }
            }
        }
    }

    /// What an aggregator does with the nested variables: at most one, reduced or kept, or two that a dot
    /// keeps.
    fn nested<'s>(
        &'s self,
        output: &'s ScheduledOutput,
        rows: &Aligned,
    ) -> Result<Nested<'s>, LowerError> {
        let vars = self.statement.vars.iter().map(|(var, _)| var);
        let mut inside = vars.filter(|var| !rows.from.iter().any(|(_, column)| column == var));
        match (inside.next(), inside.next()) {
            (None, _) => Ok(Nested::None),
            (Some(var), None) if output.nested.is_empty() => Ok(Nested::Reduced(var)),
            (Some(var), None) if rows.sparse.as_ref().is_some_and(|sparse| sparse.var == var) => {
                Err(self.not_built("a list of aggregates over lists that have only some places"))
            }
            (Some(var), None) => Ok(Nested::Kept(var)),
            (Some(_), Some(_)) => {
                let is_plain = output.aggregator.as_deref() == Some("dot")
                    && matches!(&output.body, ScheduledBody::Term(term) if term.weight.is_none() && term.measure.is_none());
                let ([(_, row), (_, col)], None, true) =
                    (&output.nested[..], inside.next(), is_plain)
                else {
                    return Err(self.not_built("an aggregate over two nested variables"));
                };
                if !self.is_along(output, [row, col]) {
                    return Err(
                        self.not_built("a dot whose arguments are not each along a variable")
                    );
                }
                Ok(Nested::Tile([row, col]))
            }
        }
    }

    /// Whether the first argument varies along no nested variable but the first of these, and the second
    /// along none but the other.
    fn is_along(&self, output: &ScheduledOutput, vars: [&Name; 2]) -> bool {
        let terms = output.body.terms();
        let args = terms[0].args.iter().zip(vars);
        let mut reads = args.flat_map(|(arg, var)| {
            let fields = arg.fields_read().into_iter();
            fields.map(move |field| (field, var))
        });
        reads.all(|(field, var)| {
            let input = self.statement.input(&field.input);
            let nested = self.statement.field(&field).map(|field| &field.nested);
            let (Ok(input), Ok(nested)) = (input, nested) else {
                return false;
            };
            nested.iter().all(|(role, _)| match input.at.get(role) {
                Some(ScheduledSubscript::Var(other)) => other == var,
                Some(ScheduledSubscript::Through(at)) => {
                    let through = self.statement.input(&at.input);
                    let mut vars = through.iter().flat_map(|input| input.at.values());
                    vars.all(|at| *at == ScheduledSubscript::Var(var.clone()))
                }
                _ => false,
            })
        })
    }

    fn call(
        &self,
        output: &ScheduledOutput,
        rows: &Aligned,
        scope: &Scope,
    ) -> Result<Option<Call>, LowerError> {
        let (Some(name), ScheduledBody::Term(term)) = (&output.aggregator, &output.body) else {
            return Ok(None);
        };
        let nested = self.nested(output, rows)?;
        self.measured(term, scope)?;
        Ok(Some(Call::new(name, term, nested, scope)))
    }

    /// A measure is that of the runs that are read.
    fn measured(&self, term: &Term, scope: &Scope) -> Result<(), LowerError> {
        let measure = term.measure.as_ref();
        if measure.is_some_and(|measure| !scope.runs.contains_key(measure.var())) {
            return Err(self.not_built("a measure of what is not read in runs"));
        }
        Ok(())
    }

    /// Whether an output has a measure, which most plans have no place for.
    fn is_measured(&self) -> bool {
        let terms = self.statement.outputs.iter();
        let mut terms = terms.flat_map(|output| output.body.terms());
        terms.any(|term| term.measure.is_some())
    }

    fn coordinates(&self, from: &[(&Name, &Name)]) -> Vec<(Name, DfExpr)> {
        let top = self.statement.top.iter().zip(self.frame.top());
        let columns = top.filter_map(|((role, target), top)| {
            let (old, _) = from.iter().find(|(_, var)| target.var() == Some(*var))?;
            // They are numbered in one way, so the columns are the same but for the role.
            let columns = top.coord.columns(role).into_iter();
            let old = top.coord.columns(old).into_iter();
            Some(
                columns
                    .zip(old)
                    .map(|((new, _), (old, _))| (new, column(&old))),
            )
        });
        columns.flatten().collect()
    }

    /// `π`: every top-level variable stays.
    fn row_by_row(
        &self,
        plan: LogicalPlan,
        rows: &Aligned,
        scope: &Scope,
    ) -> Result<LogicalPlan, LowerError> {
        let mut columns = self.coordinates(&rows.from);
        for (role, level) in self.frame.layout().listed() {
            let of_role = level.listed().into_iter();
            let of_role = of_role.flat_map(|coord| coord.columns(role));
            match (level, &rows.sparse) {
                (Level::Numbered(_), _) => columns.push((role.clone(), self.kept(rows, role)?)),
                (_, Some(sparse)) => {
                    let own = of_role.zip(&sparse.columns);
                    columns.extend(own.map(|((name, _), (old, _))| (name, column(old))));
                }
                _ => return Err(self.not_built("lists that have only some places, of nothing")),
            }
        }
        if let Some(base) = &self.statement.extends {
            let kept = self.statement.input(base)?.frame.fields().iter();
            let kept = kept.filter(|field| field.stored == Stored::Column);
            columns.extend(kept.map(|field| (field.name.clone(), column(&field.name))));
        }
        for output in &self.statement.outputs {
            let along = match (&output.nested[..], &output.body) {
                ([], _) => None,
                ([(_, var)], _) => Some(var),
                ([(_, row), (_, col)], ScheduledBody::Term(term))
                    if output.aggregator.is_none() =>
                {
                    let tile = scope.tile(&term.args[0], [row, col]);
                    let tile =
                        tile.ok_or_else(|| self.not_built("a tile computed from what is not one"))?;
                    columns.push((output.name.clone(), tile));
                    continue;
                }
                _ => return Err(self.not_built("a field with two nested variables")),
            };
            let value = match self.call(output, rows, scope)? {
                Some(call) => call.in_row(),
                None => self.assigned(output, rows, scope, along)?,
            };
            columns.push((output.name.clone(), value));
        }
        Ok(project(plan, columns)?)
    }

    /// The numbers of the places that a role of this frame has, which are those of the variable it is written at.
    fn kept(&self, rows: &Aligned, role: &Name) -> Result<DfExpr, LowerError> {
        let outputs = self.statement.outputs.iter();
        let mut nested = outputs.flat_map(|output| &output.nested);
        let own = nested.find(|(other, _)| other == role).map(|(_, var)| var);
        let base = self.statement.extends.as_ref();
        let base = base.and_then(|base| self.statement.input(base).ok()?.var(role));
        let numbers = own.or(base).and_then(|var| self.numbers(rows, var));
        numbers.ok_or_else(|| self.not_built("lists that are numbered by no input"))
    }

    /// Unnest: a nested variable becomes top-level.
    fn opened(
        &self,
        plan: LogicalPlan,
        rows: &Aligned,
        scope: &Scope,
        role: &Name,
        var: &Name,
    ) -> Result<LogicalPlan, LowerError> {
        let mut columns = self.coordinates(&rows.from);
        let own = self.numbers(rows, var);
        let own = own.unwrap_or_else(|| places(scope.lengths[var].clone()));
        columns.push((role.clone(), own));
        let mut lists = vec![role.clone()];
        for output in &self.statement.outputs {
            if output.aggregator.is_some() || !output.nested.is_empty() {
                return Err(self.not_built("an aggregate or a list next to an Unnest"));
            }
            lists.push(output.name.clone());
            let list = self.assigned(output, rows, scope, Some(var))?;
            columns.push((output.name.clone(), list));
        }
        let opened = unnest(project(plan, columns)?, &lists)?;
        let coordinates = self.frame.layout().coordinates().into_iter();
        let coordinates = coordinates.map(|(name, _)| name);
        let outputs = self.statement.outputs.iter();
        let names = coordinates.chain(outputs.map(|output| output.name.clone()));
        let ordered = names.map(|name| (name.clone(), column(&name))).collect();
        Ok(project(opened, ordered)?)
    }

    /// `γ` with the key of a group. Each has a row, so a list of aggregates has its whole length.
    fn grouped(
        &self,
        plan: LogicalPlan,
        rows: &Aligned,
        scope: &Scope,
    ) -> Result<LogicalPlan, LowerError> {
        let [(role, Target::Group(key))] = &self.statement.top[..] else {
            return Err(self.not_built("groups at each place of another top-level variable"));
        };
        let mut keys = Vec::new();
        for (name, by) in key {
            let read = &scope.reads[by];
            if read.over.is_some() {
                return Err(self.not_built("groups by what is in a list"));
            }
            keys.push(read.expr.clone().alias(key_column(role, name).as_ref()));
        }
        let mut aggregates = Vec::new();
        for output in &self.statement.outputs {
            let mut kept = output.nested.iter().map(|(_, var)| var);
            if kept.any(|var| rows.from.iter().any(|(_, column)| *column == var)) {
                return Err(self.not_built("a list of aggregates along a top-level variable"));
            }
            let call = self.call(output, rows, scope)?;
            let call = call.expect("the type checker found an aggregator");
            aggregates.push(call.over_rows().0.alias(output.name.as_ref()));
        }
        let plan = LogicalPlanBuilder::from(plan).aggregate(keys, aggregates)?;
        Ok(plan.build()?)
    }

    /// `γ` by the top-level variables that stay. Every other is reduced or becomes a list, in the order of
    /// these columns.
    fn reduced(
        &self,
        plan: LogicalPlan,
        rows: &Aligned,
        scope: &Scope,
        order: &[DfExpr],
    ) -> Result<LogicalPlan, LowerError> {
        // The lengths of lists that are in the rows are not known once the rows are gone.
        let outside = Scope {
            lengths: self.known_lengths(),
            ..scope.clone()
        };
        let mut columns = self.coordinates(&rows.from);
        let keys = columns.iter().cloned();
        let keys: Vec<_> = keys.map(|(name, old)| old.alias(name.as_ref())).collect();
        for (name, column_of) in &mut columns {
            *column_of = column(name);
        }
        let mut aggregates = Vec::new();
        self.pack_numbers(rows, order, &mut aggregates, &mut columns)?;
        for output in &self.statement.outputs {
            let name = output.name.clone();
            let is_kept = |var: &Name| output.nested.iter().any(|(_, nested)| nested == var);
            if let Some(call) = &output.aggregator {
                if rows.from.iter().any(|(_, var)| is_kept(var)) {
                    return Err(self.not_built("a list of aggregates along a top-level variable"));
                }
                let nested = self.nested(output, rows)?;
                let kept = match &nested {
                    Nested::None | Nested::Reduced(_) => &[],
                    Nested::Kept(var) => std::slice::from_ref(var),
                    Nested::Tile(vars) => &vars[..],
                };
                if kept.iter().any(|&var| !outside.lengths.contains_key(var)) {
                    return Err(self.not_built("a list whose length only the rows know"));
                }
                let ScheduledBody::Term(term) = &output.body else {
                    unreachable!("the type checker allows no aggregate of coordinates")
                };
                self.measured(term, scope)?;
                let mut inside = scope.clone();
                inside.lengths.extend(outside.lengths.clone());
                let call = Call::new(call, term, nested, &inside);
                let (aggregate, finish) = call.over_rows();
                aggregates.push(aggregate.alias(name.as_ref()));
                columns.push((name.clone(), finish(column(&name))));
            } else {
                let ([_], [_]) = (&rows.from[..], &output.nested[..]) else {
                    return Err(self.not_built("packing two variables into lists"));
                };
                let ty = match &output.body {
                    ScheduledBody::Term(term) => term.args[0].ty().clone(),
                    ScheduledBody::Point(_, genome) => index_values(genome),
                    _ => COORDINATE,
                };
                let value = self.assigned(output, rows, scope, None)?;
                let (aggregate, finish) = pack(value, &ty, order.to_vec())?;
                aggregates.push(aggregate.alias(name.as_ref()));
                columns.push((name.clone(), finish(column(&name))));
            }
        }
        let plan = match self.frame.tasks() {
            Some(count) => InTasks::new(plan, count).into_plan(),
            None => plan,
        };
        let plan = LogicalPlanBuilder::from(plan)
            .aggregate(keys, aggregates)?
            .build()?;
        Ok(project(plan, columns)?)
    }

    fn packs(&self) -> bool {
        let mut outputs = self.statement.outputs.iter();
        outputs.all(|output| output.aggregator.is_none() && output.nested.len() == 1)
    }

    /// Lists of the numbers that some rows have, for the roles that keep them.
    fn pack_numbers(
        &self,
        rows: &Aligned,
        order: &[DfExpr],
        aggregates: &mut Vec<DfExpr>,
        columns: &mut Vec<(Name, DfExpr)>,
    ) -> Result<(), LowerError> {
        for role in self
            .frame
            .layout()
            .places()
            .into_iter()
            .map(|(role, _)| role)
        {
            let outputs = self.statement.outputs.iter();
            let mut nested = outputs.flat_map(|output| &output.nested);
            let var = nested.find(|(other, _)| *other == role).map(|(_, var)| var);
            let mut from = rows.from.iter();
            let from = from.find(|(_, column)| Some(*column) == var);
            let (from, _) = from.ok_or_else(|| self.not_built("packing lists into lists"))?;
            let (aggregate, finish) = pack(column(from), &COORDINATE, order.to_vec())?;
            aggregates.push(aggregate.alias(role.as_ref()));
            columns.push((role.clone(), finish(column(&role))));
        }
        Ok(())
    }

    /// `γ` that makes lists of the rows that agree in the top-level variables that stay.
    fn packed(
        &self,
        plan: LogicalPlan,
        rows: &Aligned,
        scope: &Scope,
        order: &[DfExpr],
    ) -> Result<LogicalPlan, LowerError> {
        let mut columns = self.coordinates(&rows.from);
        let keys = columns.iter().cloned();
        let keys: Vec<_> = keys.map(|(name, old)| old.alias(name.as_ref())).collect();
        for (name, column_of) in &mut columns {
            *column_of = column(name);
        }
        let mut aggregates = Vec::new();
        self.pack_numbers(rows, order, &mut aggregates, &mut columns)?;
        for (output, field) in self.statement.outputs.iter().zip(self.frame.fields()) {
            let ty = match &field.ty {
                FieldType::Value(ty) => ty.clone(),
                FieldType::Index(ty) => index_values(&ty.into),
            };
            let value = self.assigned(output, rows, scope, None)?;
            let (aggregate, finish) = pack(value, &ty, order.to_vec())?;
            aggregates.push(aggregate.alias(output.name.as_ref()));
            columns.push((output.name.clone(), finish(column(&output.name))));
        }
        let plan = LogicalPlanBuilder::from(plan).aggregate(keys, aggregates)?;
        Ok(project(plan.build()?, columns)?)
    }

    /// Unnest: the rows that are in lists, one list for each block, are rows again. Their numbers are next to the
    /// lists.
    fn out_of_blocks(
        &self,
        plan: LogicalPlan,
        rows: &Aligned,
        role: &Name,
        var: &Name,
    ) -> Result<LogicalPlan, LowerError> {
        let outer = |field: &FieldRef| -> Result<&Name, LowerError> {
            let stored = &self.statement.field(field)?.nested;
            let (role, _) = stored.first().ok_or_else(|| {
                self.not_built("a field that is not in the lists that are opened")
            })?;
            let var = self.statement.input(&field.input)?.var(role);
            var.ok_or_else(|| self.not_built("opening lists at other places"))
        };
        let numbers = self.numbers(rows, var);
        let numbers = numbers.ok_or_else(|| self.not_built("rows that are not in lists"))?;
        let mut columns = vec![(role.clone(), numbers)];
        for output in &self.statement.outputs {
            let field = match &output.body {
                ScheduledBody::Index(Subscript::Through(field)) => field,
                ScheduledBody::Term(term) => match term.args[0].kind() {
                    TypedKind::Field(field) => field,
                    _ => return Err(self.not_built("computing a value next to an Unnest")),
                },
                _ => return Err(self.not_built("an aggregate or a list next to an Unnest")),
            };
            if outer(field)? != var {
                return Err(self.not_built("moving two variables between brackets"));
            }
            columns.push((output.name.clone(), column(&field.field)));
        }
        let lists: Vec<Name> = columns.iter().map(|(name, _)| name.clone()).collect();
        Ok(unnest(project(plan, columns)?, &lists)?)
    }

    /// Lists of what is reduced from the calls of each strip, next to the lists that the strip has:
    ///
    /// ```text
    /// sent = π[strip, place = places_of(at, v), count, …](input ⋈[strip] S)
    /// γ[strip; first(lists of S), scatter(sum)(place, count, …)](OrderedUnion[strip](S, sent))
    /// ```
    ///
    /// `S` sends no places, and is the first of its strip. So every strip has its lists, with an element for each
    /// place, whether something was sent there or not.
    fn scattered(&self, sent_rows: LogicalPlan, rows: &Aligned) -> Result<LogicalPlan, LowerError> {
        let base = self
            .statement
            .extends
            .as_ref()
            .expect("the caller found it");
        let base = self.statement.input(base)?;
        check_every_row(&base.frame)?;
        let ([top], [(role, _)]) = (base.frame.top(), &self.statement.top[..]) else {
            return Err(self.not_built("lists of aggregates at two top-level variables"));
        };
        let from = rows
            .from
            .iter()
            .find(|(_, var)| base.var(&top.role) == Some(*var));
        let (from, _) = from.expect("the rows have every variable");
        let sparse = rows.sparse.as_ref();
        let sparse =
            sparse.ok_or_else(|| self.not_built("adding aggregates of more rows to a frame"))?;
        let places = sparse.places.clone();
        let places = places.ok_or_else(|| self.not_built("a list of aggregates along runs"))?;
        let scope = self.scope(rows)?;
        if lists_of(&base.frame).len() < base.frame.fields().len() {
            return Err(self.not_built("adding aggregates to a field that is no column"));
        }
        let list = numbers_in(base, sparse.var).ok_or_else(|| self.not_built(NOT_NUMBERED))?;

        let mut sent_columns = vec![
            (Name::from(BLOCK), column(from)),
            (PLACES.into(), places),
            (LENGTH.into(), column(&self.found(base, &LENGTH.into()))),
        ];
        let no_places = literal(&HailType::array(COORDINATE), &Value::Array(vec![]));
        let mut sites = vec![
            (Name::from(BLOCK), column(&top.role)),
            (PLACES.into(), no_places),
            (LENGTH.into(), length(column(&list))),
        ];
        let mut columns = vec![(role.clone(), column(BLOCK))];
        let mut aggregates = Vec::new();
        for (i, list) in lists_of(&base.frame).into_iter().enumerate() {
            sites.push((carried(i), column(&list)));
            let name = Name::from(format!("list {i}"));
            aggregates.push(first_value(column(&carried(i)), vec![]).alias(name.as_ref()));
            columns.push((list, column(&name)));
        }
        for (i, output) in self.statement.outputs.iter().enumerate() {
            let (Some(name), ScheduledBody::Term(term), [(_, var)]) =
                (&output.aggregator, &output.body, &output.nested[..])
            else {
                return Err(self.not_built("adding aggregates of more rows to a frame"));
            };
            if var != sparse.var {
                return Err(self.not_built("a list of aggregates along another variable"));
            }
            let types: Vec<HailType> = term.args.iter().map(|arg| arg.ty().clone()).collect();
            let leaf = resolve(name, &types).expect("the type checker found it");
            let mut args = vec![column(PLACES), column(LENGTH)];
            for (j, arg) in term.args.iter().chain(&term.weight).enumerate() {
                let to = Name::from(format!(" value {i} {j}"));
                let none = literal(&HailType::array(arg.ty().clone()), &Value::Array(vec![]));
                sites.push((to.clone(), none));
                sent_columns.push((to.clone(), scope.list(arg, var)));
                args.push(column(&to));
            }
            let weighted = term.weight.is_some();
            let name = format!("scatter({name})");
            let aggregate = aggregate_udf(name, scatter(leaf), weighted).call(args);
            let name = Name::from(format!("scattered {i}"));
            aggregates.push(aggregate.alias(name.as_ref()));
            columns.push((output.name.clone(), column(&name)));
        }
        let sites = project(self.lowering.relations[&base.frame].clone(), sites)?;
        let sent = like(&sites, project(sent_rows, sent_columns)?)?;
        let union = OrderedUnion::try_new(vec![sites, sent], vec![BLOCK.into()])?;
        let lists = LogicalPlanBuilder::from(union.into_plan())
            .aggregate([column(BLOCK)], aggregates)?
            .build()?;
        Ok(project(lists, columns)?)
    }

    /// The tiles that several branches send to, one for each row of the frame that they are added to:
    ///
    /// ```text
    /// branch = π[block, from, to = searchsorted(at, lo | hi), …](input ⋈[block] S)
    /// γ[block; first(lists of S), tile(first)(from, to, …)](OrderedUnion[block](S, branches))
    /// ```
    ///
    /// An input row is a column of a tile, with lists of `from`, `to` and the values. Those of `S` are empty, and is the first of its block. So every block has a tile, and its row
    /// is done when the block is. A join with `S` after the aggregate would collect a batch of tiles.
    fn tiled(&self) -> Result<LogicalPlan, LowerError> {
        let base = self.statement.extends.as_ref();
        let base = base.ok_or_else(|| self.not_built("branches that extend no frame"))?;
        let base = self.statement.input(base)?;
        check_every_row(&base.frame)?;
        let ([top], [(block, _)]) = (base.frame.top(), &self.statement.top[..]) else {
            return Err(self.not_built("tiles at two top-level variables"));
        };
        let block_var = base.var(&top.role);
        let outputs = &self.statement.outputs;

        let mut sites = vec![(Name::from(BLOCK), column(&top.role))];
        let no_places = literal(&HailType::array(COORDINATE), &Value::Array(vec![]));
        sites.extend([FROM, TO].map(|name| (name.into(), no_places.clone())));
        sites.push((AT_COL.into(), int(0)));
        let mut columns = vec![(block.clone(), column(BLOCK))];
        let mut aggregates = Vec::new();
        for (i, list) in lists_of(&base.frame).into_iter().enumerate() {
            sites.push((carried(i), column(&list)));
            let name = Name::from(format!("list {i}"));
            aggregates.push(first_value(column(&carried(i)), vec![]).alias(name.as_ref()));
            columns.push((list, column(&name)));
        }
        for (i, output) in outputs.iter().enumerate() {
            let is_first = output.aggregator.as_deref() == Some("first");
            let ty = output.body.terms().first().map(|term| term.args[0].ty());
            let tile = ty.filter(|_| is_first).and_then(tile_of_first);
            let Some((ty, tile)) = ty.zip(tile) else {
                return Err(self.not_built("a tile of this aggregator and type"));
            };
            let [(_, row), (_, col)] = &output.nested[..] else {
                return Err(self.not_built("a tile that is not over two variables"));
            };
            if i == 0 {
                let list = numbers_in(base, row).ok_or_else(|| self.not_built(NOT_NUMBERED))?;
                sites.push((LENGTH.into(), length(column(&list))));
            }
            let none = literal(&HailType::array(ty.clone()), &Value::Array(vec![]));
            sites.push((sent(i), none));
            let args = [FROM, TO, LENGTH, AT_COL].map(column).into_iter();
            let args = args.chain([self.count(col)?, column(&sent(i))]).collect();
            let tile = aggregate_udf(TILE_OF_FIRST.into(), tile, false).call(args);
            let name = Name::from(format!("tile {i}"));
            aggregates.push(tile.alias(name.as_ref()));
            columns.push((output.name.clone(), column(&name)));
        }

        let sites = project(self.lowering.relations[&base.frame].clone(), sites)?;
        let branches = outputs.iter().map(|output| output.body.branches()).max();
        let mut plans = vec![sites];
        for i in 0..branches.unwrap_or(0) {
            plans.push(like(&plans[0], self.branch(base, block_var, i)?)?);
        }
        let union = OrderedUnion::try_new(plans, vec![BLOCK.into()])?;
        let tiles = LogicalPlanBuilder::from(union.into_plan())
            .aggregate([column(BLOCK)], aggregates)?
            .build()?;
        Ok(project(tiles, columns)?)
    }

    /// What one branch sends to the tiles: a row for each row of its input, with lists of the places that each
    /// of its calls or runs covers, and of the values.
    fn branch(
        &self,
        base: &ScheduledInput,
        block: Option<&Name>,
        i: usize,
    ) -> Result<LogicalPlan, LowerError> {
        // A place is in the lists where the flag is true, and only there, so it is not looked at again.
        let mut found: Option<&ScheduledInput> = None;
        for output in &self.statement.outputs {
            let weight = output
                .body
                .terms()
                .get(i)
                .and_then(|term| term.weight.as_ref());
            let Some(TypedKind::Field(flag)) = weight.map(TypedExpr::kind) else {
                return Err(self.not_built("a branch with no flag for where it has something"));
            };
            let input = self.statement.input(&flag.input)?;
            let field = self.statement.field(flag)?;
            let is_flag = matches!(input.frame.kind(), ScheduledKind::Strips(read)
                if read.fill(&field.name) == Some(&Value::Bool(false)))
                && field.stored == Stored::Constant(Value::Bool(true));
            if !is_flag || found.is_some_and(|found| found.name != input.name) {
                return Err(self.not_built("a branch with no flag for where it has something"));
            }
            found = Some(input);
        }
        let input = found.ok_or_else(|| self.not_built("a branch that reads nothing"))?;
        let layout = input.frame.layout();
        let ([of_block, of_col], [(along, coord)]) = (input.frame.top(), &layout.sparse()[..])
        else {
            return Err(self.not_built("a branch of what is not in lists for each strip"));
        };
        let nested = &self.statement.outputs[0].nested;
        let same = self.statement.outputs.iter();
        let ([(_, row), (_, col)], true) = (
            &nested[..],
            same.clone().all(|output| output.nested == *nested),
        ) else {
            return Err(self.not_built("tiles that are not over the same two variables"));
        };
        if input.var(&of_block.role) != block || input.var(&of_col.role) != Some(col) {
            return Err(self.not_built("a branch of other strips or columns"));
        }
        // The list that the coordinates are looked for in, which is in order.
        let numbers = numbers_in(base, row).ok_or_else(|| self.not_built(NOT_NUMBERED))?;
        let (list, ty) = match input.at.get(*along) {
            Some(ScheduledSubscript::Var(var)) if var == row => (numbers.clone(), COORDINATE),
            Some(ScheduledSubscript::Through(at)) if at.input == base.name => {
                let field = self.statement.field(at)?;
                let is_over_row =
                    matches!(&field.nested[..], [(role, _)] if base.var(role) == Some(row));
                let (FieldType::Index(ty), true) = (&field.ty, is_over_row) else {
                    return Err(self.not_built("a branch that is not read through a list"));
                };
                (field.name.clone(), index_values(&ty.into))
            }
            _ => return Err(self.not_built("a branch that is not read through a list")),
        };

        let sites = project(
            self.lowering.relations[&base.frame].clone(),
            vec![
                (LISTED.into(), column(&base.frame.top()[0].role)),
                (PLACES.into(), shared(column(&list), &ty.arrow())),
                (LENGTH.into(), length(column(&list))),
            ],
        )?;
        // A coordinate is a stretch of one.
        let (ends, listed) = match &coord.columns(along)[..] {
            [(place, ty)] => {
                let next = element(0, &ty.arrow()) + int(1);
                let next = zip_map(vec![column(place)], next);
                ([column(place), next], column(place))
            }
            [(lo, _), (hi, _)] => ([column(lo), column(hi)], column(lo)),
            _ => return Err(self.not_built("a branch with a coordinate of several columns")),
        };
        let [from, to] = ends.map(|end| searchsorted(vec![column(PLACES)], vec![end]));
        let mut columns = vec![
            (BLOCK.into(), column(&of_block.role)),
            (FROM.into(), from),
            (TO.into(), to),
            (LENGTH.into(), column(LENGTH)),
            (AT_COL.into(), column(&of_col.role)),
        ];
        let mut scope = Scope::default();
        scope.lengths.insert(row.clone(), length(listed));
        for field in input.frame.fields() {
            let read = Read {
                expr: stored(&input.frame, field),
                over: (field.stored == Stored::Column).then(|| row.clone()),
            };
            let name = FieldRef::new(&input.name, &field.name);
            scope.reads.insert(name, read);
        }
        for (j, output) in same.enumerate() {
            let [value] = &output.body.terms()[i].args[..] else {
                return Err(self.not_built("a tile of an aggregator with several arguments"));
            };
            if value
                .fields_read()
                .iter()
                .any(|field| field.input != input.name)
            {
                return Err(self.not_built("a branch that computes from two inputs"));
            }
            columns.push((sent(j), scope.list(value, row)));
        }
        let rows = self.lowering.relations[&input.frame].clone();
        let on = (vec![of_block.role.as_ref()], vec![LISTED]);
        let joined = LogicalPlanBuilder::from(rows).join(sites, JoinType::Inner, on, None)?;
        Ok(project(joined.build()?, columns)?)
    }

    /// How many coordinates a variable has.
    fn count(&self, var: &Name) -> Result<DfExpr, LowerError> {
        let dimension = self.statement.dimension(var)?;
        let mut known = self.lowering.lengths.iter();
        let known = known.find(|(other, _)| other == dimension);
        let (_, count) =
            known.ok_or_else(|| self.not_built("a list whose length only the rows know"))?;
        Ok(count.clone())
    }

    fn known_lengths(&self) -> std::collections::BTreeMap<Name, DfExpr> {
        let vars = self.statement.vars.iter();
        vars.filter_map(|(var, dimension)| {
            let mut known = self.lowering.lengths.iter();
            let (_, length) = known.find(|(other, _)| other == dimension)?;
            Some((var.clone(), length.clone()))
        })
        .collect()
    }
}
