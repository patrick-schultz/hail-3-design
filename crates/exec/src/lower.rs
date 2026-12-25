//! The translation from scheduled frames to DataFusion logical plans. It makes no choices.
//!
//! Each frame becomes one relation, whose columns are those of its layout. A small materialized
//! frame is a value in the plans that read it, as an uncorrelated scalar subquery.
//!
//! A form that is not built is an error that names the frame. Not built yet: joins; aggregates with
//! keys; more than one nested variable in a field or an aggregate; giving the scan the places of a
//! gather. That is a projection after it, which DataFusion moves into a Parquet scan but still runs
//! on whole lists.

use std::collections::HashMap;
use std::sync::Arc;

use datafusion::common::DataFusionError;
use datafusion::datasource::provider_as_source;
use datafusion::functions_window::expr_fn::row_number;
use datafusion::logical_expr::{
    Expr as DfExpr, ExprFunctionExt, LogicalPlan, LogicalPlanBuilder, Subquery, cast,
};
use hail_core::expr::FieldRef;
use hail_core::frames::{
    Body, Dimension, FrameError, Places, ReadPart, Scheduled, ScheduledAction, ScheduledField,
    ScheduledInput, ScheduledKind, ScheduledOutput, ScheduledStatement, Subscript, THIS,
};
use hail_core::functions::lists::take_places;
use hail_core::layout::{COORDINATE, Layout, Stored, schema};
use hail_core::types::Name;

use crate::df_ext::Materialized;
use crate::primitives::{
    Call, Nested, Read, Scope, column, int, length, pack, pick, places, project, unnest,
};

/// Where stored frames come from.
pub trait Source {
    /// The relation of a read: its top-level coordinates, sorted, and every place of its fields.
    fn scan(&self, frame: &Scheduled) -> Result<LogicalPlan, DataFusionError>;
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
    /// The materialized frames, each after those it reads, and what to fill with its rows.
    pub materialized: Vec<(Step, Arc<Materialized>)>,
    pub action: Step,
    /// The layout of the action's result.
    pub layout: Layout,
}

/// A plan that is run by itself.
#[derive(Debug)]
pub struct Step {
    pub plan: LogicalPlan,
    /// The number of entries on a stored row that it reads, or 1 if it reads none.
    pub width: usize,
}

pub fn lower(action: &ScheduledAction, source: &dyn Source) -> Result<Lowered, LowerError> {
    let mut lowering = Lowering {
        source,
        relations: HashMap::new(),
        lengths: Vec::new(),
        materialized: Vec::new(),
    };
    for frame in action.frames() {
        lowering.frame(frame)?;
    }
    let ScheduledAction::Collect(frame) = action;
    if frame
        .fields()
        .iter()
        .any(|field| field.value_type().is_none())
    {
        return Err(not_built(frame, "returning an index field"));
    }
    let order = frame
        .top()
        .iter()
        .map(|top| column(&top.role).sort(true, false));
    let order: Vec<_> = order.collect();
    let mut plan = LogicalPlanBuilder::from(lowering.relations[frame].clone());
    if !order.is_empty() {
        plan = plan.sort(order)?;
    }
    Ok(Lowered {
        materialized: lowering.materialized,
        action: Step {
            plan: plan.build()?,
            width: width(frame),
        },
        layout: frame.layout(),
    })
}

fn not_built(frame: &Scheduled, form: &'static str) -> LowerError {
    LowerError::NotBuilt {
        frame: frame.to_string(),
        form,
    }
}

/// The most places that a stored list has, of those in the plan of a frame.
fn width(frame: &Scheduled) -> usize {
    let of_inputs = frame.inputs().into_iter();
    let of_inputs = of_inputs
        .filter(|input| !input.is_materialized())
        .map(width);
    let read = match frame.kind() {
        ScheduledKind::Read(parts) => &parts[..],
        _ => &[],
    };
    let nested = read.iter().flat_map(|part| &part.nested);
    let stored = nested.map(|(_, places)| places.stored());
    stored.chain(of_inputs).max().unwrap_or(1)
}

struct Lowering<'a> {
    source: &'a dyn Source,
    /// The relation of each frame, for each of its readers to use.
    relations: HashMap<&'a Scheduled, LogicalPlan>,
    /// The number of places of each dimension that is held in lists.
    lengths: Vec<(Dimension, DfExpr)>,
    materialized: Vec<(Step, Arc<Materialized>)>,
}

impl<'a> Lowering<'a> {
    fn frame(&mut self, frame: &'a Scheduled) -> Result<(), LowerError> {
        let plan = match frame.kind() {
            ScheduledKind::Read(parts) => self.read(frame, parts)?,
            ScheduledKind::Compact { of, keep, .. } => {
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
            ScheduledKind::Statement(statement) => Lines {
                lowering: self,
                frame,
                statement,
            }
            .plan()?,
        };
        check_columns(frame, &plan)?;
        let plan = if frame.is_materialized() {
            self.materialize(frame, plan)?
        } else {
            plan
        };
        self.relations.insert(frame, plan);
        if frame.is_value() {
            for field in frame.fields() {
                if let [(_, dimension)] = &field.nested[..] {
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
        let order = frame
            .top()
            .iter()
            .map(|top| column(&top.role).sort(true, false));
        let order: Vec<_> = order.collect();
        let plan = if order.is_empty() {
            plan
        } else {
            LogicalPlanBuilder::from(plan)
                .sort(order.clone())?
                .build()?
        };
        let table = Arc::new(Materialized::new(Arc::clone(plan.schema().inner()), order));
        let name = format!("materialized_{}", self.materialized.len());
        let width = width(frame);
        let step = Step { plan, width };
        self.materialized.push((step, Arc::clone(&table) as _));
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
        Ok(DfExpr::ScalarSubquery(Subquery {
            subquery: Arc::new(subquery),
            outer_ref_columns: vec![],
            spans: datafusion::common::Spans::new(),
        }))
    }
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
        Stored::Coordinate => column(&frame.top()[0].role),
        Stored::Column => column(&field.name),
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

/// One statement, over at most one relation. Every other input is a value.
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
        let mut relations = self
            .statement
            .inputs
            .iter()
            .filter(|input| !input.frame.is_value());
        let relation = relations.next();
        // The variables that are columns of an input: the role each is, and the variable.
        let rows = |input: &'l ScheduledInput| -> Result<Vec<(&'l Name, &'l Name)>, LowerError> {
            let top = input.frame.top().iter().map(|top| {
                let var = input.var(&top.role);
                Ok((&top.role, var.ok_or_else(|| self.not_built("a join"))?))
            });
            top.collect()
        };
        let from = relation.map_or(Ok(vec![]), rows)?;
        for other in relations {
            // The same rows can be read twice, with their lists at different places.
            if relation.is_none_or(|input| input.frame != other.frame) || rows(other)? != from {
                return Err(self.not_built("a join"));
            }
        }
        if (1..from.len()).any(|i| from[..i].iter().any(|(_, var)| *var == from[i].1)) {
            return Err(self.not_built("reading a frame along its diagonal"));
        }
        let plan = match relation {
            Some(input) => self.lowering.relations[&input.frame].clone(),
            None => LogicalPlanBuilder::empty(true).build()?,
        };
        let scope = self.scope(&from)?;

        let is_column = |var: &Name| from.iter().any(|(_, column)| *column == var);
        let is_top = |var: &Name| self.statement.top.iter().any(|(_, top)| top == var);
        let mut opened = self.statement.top.iter().filter(|(_, var)| !is_column(var));
        let every_row = from.iter().all(|(_, var)| is_top(var));
        match (opened.next(), opened.next(), every_row) {
            (None, _, true) => self.row_by_row(plan, &from, &scope),
            (Some((role, var)), None, true) => self.opened(plan, &from, &scope, role, var),
            (None, _, false) if self.statement.top.is_empty() => self.reduced(plan, &from, &scope),
            (None, _, false) => Err(self.not_built("a reduction that keeps a top-level variable")),
            _ => Err(self.not_built("moving two variables between brackets")),
        }
    }

    fn scope(&self, from: &[(&Name, &Name)]) -> Result<Scope, LowerError> {
        let mut scope = Scope::default();
        let is_column = |var: &Name| from.iter().any(|(_, column)| *column == var);
        for input in &self.statement.inputs {
            for field in input.frame.fields() {
                let mut gathered = None;
                let over = match &field.nested[..] {
                    [] => None,
                    [(role, _)] => match input.at.get(role) {
                        Some(Subscript::Var(var)) => Some(var.clone()),
                        Some(Subscript::Through(index)) => {
                            let (places, var) = self.places(index)?;
                            if is_column(&var) {
                                return Err(self.not_built("a gather to a top-level variable"));
                            }
                            gathered = Some(places);
                            Some(var)
                        }
                        // The statement cannot read it.
                        None => continue,
                    },
                    _ => return Err(self.not_built("a field with two nested variables")),
                };
                let name = FieldRef::new(&input.name, &field.name);
                let expr = if input.frame.is_value() {
                    self.lowering.value(&input.frame, field)?
                } else {
                    stored(&input.frame, field)
                };
                let expr = match gathered {
                    Some(places) => take_places(expr, places),
                    None => expr,
                };
                let column_of = |var: &Name| from.iter().find(|(_, column)| *column == var);
                let read = match over.as_ref().and_then(column_of) {
                    Some((role, _)) => Read {
                        expr: pick(expr, column(role)),
                        over: None,
                    },
                    None => {
                        // A list on the row says how long the lists over its variable are.
                        if let Some(var) = &over {
                            let known = scope.lengths.entry(var.clone());
                            known.or_insert_with(|| length(expr.clone()));
                        }
                        Read { expr, over }
                    }
                };
                scope.reads.insert(name, read);
            }
        }
        Ok(scope)
    }

    /// The list that an index field of a small frame is, and the variable it is over.
    fn places(&self, index: &FieldRef) -> Result<(DfExpr, Name), LowerError> {
        let input = self.statement.input(&index.input)?;
        let field = self.statement.field(index)?;
        let var = match &field.nested[..] {
            [(role, _)] => input.var(role),
            _ => None,
        };
        match var {
            Some(var) if input.frame.is_value() => {
                Ok((self.lowering.value(&input.frame, field)?, var.clone()))
            }
            _ => Err(self.not_built("a gather through what is not a list of a small frame")),
        }
    }

    /// An output that no aggregator combines, along a nested variable or with one value on each row.
    fn assigned(
        &self,
        output: &ScheduledOutput,
        from: &[(&Name, &Name)],
        scope: &Scope,
        along: Option<&Name>,
    ) -> Result<DfExpr, LowerError> {
        let of_row = |expr: DfExpr| match along {
            None => expr,
            Some(var) => {
                let count = scope.lengths[var].clone();
                datafusion::functions_nested::expr_fn::array_repeat(expr, count)
            }
        };
        match &output.body {
            Body::Term(term) => Ok(match along {
                Some(var) => scope.list(&term.args[0], var),
                None => scope.value(&term.args[0]),
            }),
            Body::Index(Subscript::Through(field)) => {
                let read = &scope.reads[field];
                Ok(if read.over.is_some() {
                    read.expr.clone()
                } else {
                    of_row(read.expr.clone())
                })
            }
            Body::Index(Subscript::Var(var)) => {
                match from.iter().find(|(_, column)| *column == var) {
                    Some((role, _)) => Ok(of_row(column(role))),
                    None if along == Some(var) => Ok(places(scope.lengths[var].clone())),
                    None => Err(self.not_built("the coordinates of a variable that is reduced")),
                }
            }
        }
    }

    /// What an aggregator does with the nested variable: at most one, reduced or kept.
    fn nested<'s>(
        &'s self,
        output: &'s ScheduledOutput,
        from: &[(&Name, &Name)],
    ) -> Result<Nested<'s>, LowerError> {
        let vars = self.statement.vars.iter().map(|(var, _)| var);
        let mut inside = vars.filter(|var| !from.iter().any(|(_, column)| column == var));
        match (inside.next(), inside.next()) {
            (None, _) => Ok(Nested::None),
            (Some(var), None) if output.nested.is_empty() => Ok(Nested::Reduced(var)),
            (Some(var), None) => Ok(Nested::Kept(var)),
            _ => Err(self.not_built("an aggregate over two nested variables")),
        }
    }

    fn call(
        &self,
        output: &ScheduledOutput,
        from: &[(&Name, &Name)],
        scope: &Scope,
    ) -> Result<Option<Call>, LowerError> {
        let (Some(name), Body::Term(term)) = (&output.aggregator, &output.body) else {
            return Ok(None);
        };
        let nested = self.nested(output, from)?;
        Ok(Some(Call::new(
            name,
            &term.args,
            term.weight.as_ref(),
            nested,
            scope,
        )))
    }

    fn coordinates(&self, from: &[(&Name, &Name)]) -> Vec<(Name, DfExpr)> {
        let top = self.statement.top.iter();
        top.filter_map(|(role, var)| {
            let (old, _) = from.iter().find(|(_, column)| *column == var)?;
            Some((role.clone(), column(old)))
        })
        .collect()
    }

    /// `π`: every top-level variable stays.
    fn row_by_row(
        &self,
        plan: LogicalPlan,
        from: &[(&Name, &Name)],
        scope: &Scope,
    ) -> Result<LogicalPlan, LowerError> {
        let mut columns = self.coordinates(from);
        if let Some(base) = &self.statement.extends {
            let kept = self.statement.input(base)?.frame.fields().iter();
            let kept = kept.filter(|field| field.stored == Stored::Column);
            columns.extend(kept.map(|field| (field.name.clone(), column(&field.name))));
        }
        for output in &self.statement.outputs {
            let along = match &output.nested[..] {
                [] => None,
                [(_, var)] => Some(var),
                _ => return Err(self.not_built("a field with two nested variables")),
            };
            let value = match self.call(output, from, scope)? {
                Some(call) => call.in_row(),
                None => self.assigned(output, from, scope, along)?,
            };
            columns.push((output.name.clone(), value));
        }
        Ok(project(plan, columns)?)
    }

    /// Unnest: a nested variable becomes top-level.
    fn opened(
        &self,
        plan: LogicalPlan,
        from: &[(&Name, &Name)],
        scope: &Scope,
        role: &Name,
        var: &Name,
    ) -> Result<LogicalPlan, LowerError> {
        let mut columns = self.coordinates(from);
        columns.push((role.clone(), places(scope.lengths[var].clone())));
        let mut lists = vec![role.clone()];
        for output in &self.statement.outputs {
            if output.aggregator.is_some() || !output.nested.is_empty() {
                return Err(self.not_built("an aggregate or a list next to an Unnest"));
            }
            lists.push(output.name.clone());
            let list = self.assigned(output, from, scope, Some(var))?;
            columns.push((output.name.clone(), list));
        }
        let opened = unnest(project(plan, columns)?, &lists)?;
        let top = self.statement.top.iter().map(|(role, _)| role);
        let names = top.chain(self.statement.outputs.iter().map(|output| &output.name));
        let ordered = names.map(|name| (name.clone(), column(name))).collect();
        Ok(project(opened, ordered)?)
    }

    /// `γ` with no keys: every top-level variable is reduced or becomes a list.
    fn reduced(
        &self,
        plan: LogicalPlan,
        from: &[(&Name, &Name)],
        scope: &Scope,
    ) -> Result<LogicalPlan, LowerError> {
        // The lengths of lists that are in the rows are not known once the rows are gone.
        let outside = Scope {
            reads: scope.reads.clone(),
            lengths: self.known_lengths(),
        };
        let mut aggregates = Vec::new();
        let mut columns = Vec::new();
        for output in &self.statement.outputs {
            let name = output.name.clone();
            let is_kept = |var: &Name| output.nested.iter().any(|(_, nested)| nested == var);
            if let Some(call) = &output.aggregator {
                if from.iter().any(|(_, var)| is_kept(var)) {
                    return Err(self.not_built("a list of aggregates along a top-level variable"));
                }
                let nested = self.nested(output, from)?;
                if let Nested::Kept(var) = nested
                    && !outside.lengths.contains_key(var)
                {
                    return Err(self.not_built("a list whose length only the rows know"));
                }
                let Body::Term(term) = &output.body else {
                    unreachable!("the type checker allows no aggregate of coordinates")
                };
                let weight = term.weight.as_ref();
                let mut inside = Scope {
                    reads: scope.reads.clone(),
                    lengths: scope.lengths.clone(),
                };
                inside.lengths.extend(outside.lengths.clone());
                let call = Call::new(call, &term.args, weight, nested, &inside);
                let (aggregate, finish) = call.over_rows();
                aggregates.push(aggregate.alias(name.as_ref()));
                columns.push((name.clone(), finish(column(&name))));
            } else {
                let ([(role, _)], [_]) = (from, &output.nested[..]) else {
                    return Err(self.not_built("packing two variables into lists"));
                };
                let ty = match &output.body {
                    Body::Term(term) => term.args[0].ty().clone(),
                    Body::Index(_) => COORDINATE,
                };
                let value = self.assigned(output, from, scope, None)?;
                let (aggregate, finish) = pack(value, &ty, column(role))?;
                aggregates.push(aggregate.alias(name.as_ref()));
                columns.push((name.clone(), finish(column(&name))));
            }
        }
        let none: Vec<DfExpr> = vec![];
        let plan = LogicalPlanBuilder::from(plan)
            .aggregate(none, aggregates)?
            .build()?;
        Ok(project(plan, columns)?)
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
