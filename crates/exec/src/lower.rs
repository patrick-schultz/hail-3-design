//! The translation from scheduled frames to DataFusion logical plans. It makes no choices.
//!
//! Each frame becomes one relation, whose columns are those of its layout. A small materialized
//! frame is a value in the plans that read it, as an uncorrelated scalar subquery.
//!
//! A Lookup in a subscript is a left join on the key, and a group on the left is an aggregate by the key.
//!
//! A form that is not built is an error that names the frame. Not built yet: other joins; a reduction
//! that keeps a top-level variable; more than one nested variable in a field or an aggregate; giving
//! the scan the places of a gather. That is a projection after it, which DataFusion moves into a
//! Parquet scan but still runs on whole lists.

use std::collections::HashMap;
use std::sync::Arc;

use datafusion::common::{DataFusionError, JoinType};
use datafusion::datasource::provider_as_source;
use datafusion::functions_window::expr_fn::row_number;
use datafusion::logical_expr::{
    Expr as DfExpr, ExprFunctionExt, LogicalPlan, LogicalPlanBuilder, Subquery, cast,
};
use hail_core::expr::FieldRef;
use hail_core::frames::{
    Dimension, FrameError, Lookup, Places, ReadPart, Scheduled, ScheduledAction, ScheduledBody,
    ScheduledField, ScheduledInput, ScheduledKind, ScheduledOutput, ScheduledStatement,
    ScheduledSubscript, Subscript, THIS, Target,
};
use hail_core::functions::lists::{search, take_place, take_places};
use hail_core::layout::{COORDINATE, Layout, Stored, key_column, schema};
use hail_core::types::Name;

use crate::df_ext::Materialized;
use crate::primitives::{
    Call, Nested, Read, Scope, column, in_order, int, length, pack, places, project, unnest,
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
    let order = in_order(coordinates(frame));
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
        ScheduledKind::Read { parts, .. } => &parts[..],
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
            ScheduledKind::Read { parts, .. } => self.read(frame, parts)?,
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
        let order = in_order(coordinates(frame));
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

/// The column that a field has once its input was joined. No other column has a space in its name.
fn found(input: &ScheduledInput, field: &ScheduledField) -> Name {
    format!("{} {}", input.name, field.name).into()
}

/// A field of a relation, as an expression over its columns.
fn stored(frame: &Scheduled, field: &ScheduledField) -> DfExpr {
    match &field.stored {
        Stored::Coordinate => column(&frame.top()[0].role),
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

/// One statement, over at most one relation. Every other input is a value, or its rows are looked up.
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
            .filter(|input| !input.frame.is_value() && input.lookup().is_none());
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
        let plan = self.joined(plan, relation)?;
        let scope = self.scope(&from)?;

        let top = self.statement.top.iter();
        let top = top.map(|(role, target)| Some((role, target.var()?)));
        let Some(top) = top.collect::<Option<Vec<(&Name, &Name)>>>() else {
            return self.grouped(plan, &from, &scope);
        };
        let is_column = |var: &Name| from.iter().any(|(_, column)| *column == var);
        let is_top = |var: &Name| top.iter().any(|(_, top)| *top == var);
        let mut opened = top.iter().filter(|(_, var)| !is_column(var));
        let every_row = from.iter().all(|(_, var)| is_top(var));
        match (opened.next(), opened.next(), every_row) {
            (None, _, true) => self.row_by_row(plan, &from, &scope),
            (Some((role, var)), None, true) => self.opened(plan, &from, &scope, role, var),
            (None, _, false) if self.statement.top.is_empty() => {
                let order = relation.map_or(vec![], |input| coordinates(&input.frame));
                self.reduced(plan, &from, &scope, &order)
            }
            (None, _, false) => Err(self.not_built("a reduction that keeps a top-level variable")),
            _ => Err(self.not_built("moving two variables between brackets")),
        }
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
            let fields = fields.map(|field| (found(input, field), stored(&input.frame, field)));
            let table = self.lowering.relations[&input.frame].clone();
            let table = project(table, fields.collect())?;
            let key = key.iter().map(|field| {
                let field = self.statement.field(field)?;
                Ok(column(&found(input, field)))
            });
            let key = key.collect::<Result<Vec<_>, LowerError>>()?;
            plan = LogicalPlanBuilder::from(plan)
                .join_with_expr_keys(table, JoinType::Left, (asked, key), None)?
                .build()?;
        }
        Ok(plan)
    }

    fn scope(&self, from: &[(&Name, &Name)]) -> Result<Scope, LowerError> {
        let mut scope = Scope::default();
        for input in &self.statement.inputs {
            for field in input.frame.fields() {
                let name = FieldRef::new(&input.name, &field.name);
                let Some(read) = self.read(from, input, field)? else {
                    continue;
                };
                // A list on the row says how long the lists over its variable are.
                if let Some(var) = &read.over {
                    let known = scope.lengths.entry(var.clone());
                    known.or_insert_with(|| length(read.expr.clone()));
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
        from: &[(&Name, &Name)],
        input: &ScheduledInput,
        field: &ScheduledField,
    ) -> Result<Option<Read>, LowerError> {
        let expr = if input.frame.is_value() {
            self.lowering.value(&input.frame, field)?
        } else if input.lookup().is_some() {
            if !field.nested.is_empty() {
                return Ok(None);
            }
            column(&found(input, field))
        } else {
            stored(&input.frame, field)
        };
        let role = match &field.nested[..] {
            [] => return Ok(Some(Read { expr, over: None })),
            [(role, _)] => role,
            _ => return Err(self.not_built("a field with two nested variables")),
        };
        Ok(match input.at.get(role) {
            None | Some(ScheduledSubscript::Lookup(_)) => None,
            Some(ScheduledSubscript::Var(var)) => {
                let mut columns = from.iter();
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
            Some(ScheduledSubscript::Through(index)) => {
                let through = self.statement.input(&index.input)?;
                let places = self.read(from, through, self.statement.field(index)?)?;
                places.map(|places| Read {
                    expr: match places.over {
                        Some(_) => take_places(expr, places.expr),
                        None => take_place(expr, places.expr),
                    },
                    over: places.over,
                })
            }
        })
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
            ScheduledBody::Index(Subscript::Through(field)) => {
                let read = &scope.reads[field];
                Ok(if read.over.is_some() {
                    read.expr.clone()
                } else {
                    of_row(read.expr.clone())
                })
            }
            ScheduledBody::Index(Subscript::Var(var)) => {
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
        let (Some(name), ScheduledBody::Term(term)) = (&output.aggregator, &output.body) else {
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
        from: &[(&Name, &Name)],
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
            if kept.any(|var| from.iter().any(|(_, column)| *column == var)) {
                return Err(self.not_built("a list of aggregates along a top-level variable"));
            }
            let call = self.call(output, from, scope)?;
            let call = call.expect("the type checker found an aggregator");
            aggregates.push(call.over_rows().0.alias(output.name.as_ref()));
        }
        let plan = LogicalPlanBuilder::from(plan).aggregate(keys, aggregates)?;
        Ok(plan.build()?)
    }

    /// `γ` with no keys: every top-level variable is reduced or becomes a list, in the order of these
    /// columns.
    fn reduced(
        &self,
        plan: LogicalPlan,
        from: &[(&Name, &Name)],
        scope: &Scope,
        order: &[DfExpr],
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
                let ScheduledBody::Term(term) = &output.body else {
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
                let ([_], [_]) = (from, &output.nested[..]) else {
                    return Err(self.not_built("packing two variables into lists"));
                };
                let ty = match &output.body {
                    ScheduledBody::Term(term) => term.args[0].ty().clone(),
                    ScheduledBody::Index(_) | ScheduledBody::Lookup(_) => COORDINATE,
                };
                let value = self.assigned(output, from, scope, None)?;
                let (aggregate, finish) = pack(value, &ty, order.to_vec())?;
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
