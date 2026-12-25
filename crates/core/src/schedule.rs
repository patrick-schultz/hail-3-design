//! The pass that turns unscheduled frames into scheduled frames.
//!
//! There is one schedule so far, for dense entries stored as a list for each row. The rows are read
//! at full width, so what is computed from the entries of a row joins its row with no join. A frame
//! over the columns alone is small: it is materialized as lists, and is a value to its readers.
//!
//! - A pass over the rows is one relation that grows. It has every field its reader needs, at every
//!   filter on the way, and a statement over the rows adds to it.
//! - The entries are read at one set of columns, the nearest that every reader's come from. A reader
//!   of fewer columns gathers them, in the statement that uses them.
//! - A reduction over the rows ends a pass. Those that could run side by side share one.
//! - A frame that two passes need is computed in both.
//! - A sort is of a small frame, or of a table that has no entries.
//!
//! Anything else is an error that names the frame. Not built yet: the blocked order; boxes, limits
//! and sizes in bytes; missing rows; sparse layouts; reductions of the rows at two sets of columns in
//! one pass; joins, products, and everything else on the design page.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use crate::expr::{Expr, FieldRef, TypedExpr};
use crate::frames::{
    Action, Body, Branch, Cell, Dimension, FieldType, Frame, FrameError, FrameKind, Place, Places,
    ReadPart, Scheduled, ScheduledAction, ScheduledInput, ScheduledOutput, ScheduledStatement,
    Statement, Subscript, THIS, Term,
};
use crate::types::Name;

/// What is known of the stored datasets.
pub trait Metadata {
    /// The number of coordinates of a stored dimension.
    fn coordinates(&self, dimension: &Dimension) -> usize;
    /// Whether the entries over a stored dimension are lists along it, with a list on each row.
    fn is_in_lists(&self, dimension: &Dimension) -> bool;
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ScheduleError {
    #[error("{frame}: {form} is not built yet")]
    NotBuilt { frame: String, form: &'static str },
    /// A scheduled frame did not type-check, which is a mistake in this pass.
    #[error(transparent)]
    Frame(#[from] FrameError),
}

type Result<T, E = ScheduleError> = std::result::Result<T, E>;

fn not_built<T>(frame: &Frame, form: &'static str) -> Result<T> {
    Err(ScheduleError::NotBuilt {
        frame: frame.to_string(),
        form,
    })
}

pub fn schedule(action: &Action, metadata: &dyn Metadata) -> Result<ScheduledAction> {
    Ok(ScheduledAction::Collect(
        Scheduler::new(action, metadata)?.result(action)?,
    ))
}

/// A field of an unscheduled frame.
type Field = (Frame, Name);

/// A scheduled frame, and the column that holds each unscheduled field in it. A field over a
/// dimension that was then filtered is in the same column.
#[derive(Clone)]
struct Columns {
    frame: Scheduled,
    names: HashMap<Field, Name>,
    /// The sets of columns that the lists of a pass over the rows are over, and the role of each.
    sets: Vec<(Dimension, Name)>,
}

/// A field that a pass over the rows has to have.
#[derive(Clone, PartialEq, Eq)]
struct Want {
    of: Field,
    /// The columns it is needed at, if it varies along them.
    cols: Option<Dimension>,
}

/// A statement over the rows, the columns, or both.
struct Form<'a> {
    statement: &'a Statement,
    row: Option<&'a (Name, Dimension)>,
    col: Option<&'a (Name, Dimension)>,
}

impl Form<'_> {
    fn branch(&self) -> &Branch {
        &self.statement.branches[0]
    }

    fn keeps(&self, var: Option<&(Name, Dimension)>) -> bool {
        var.is_some_and(|(var, _)| !self.branch().is_reduced(var))
    }

    fn body(&self, output: &Name) -> &Body {
        let mut outputs = self.statement.outputs.iter().zip(&self.branch().values);
        let (_, body) = outputs
            .find(|((name, _), _)| name == output)
            .expect("the frame has the field");
        body
    }

    /// Whether it reduces the rows, and so ends a pass over them.
    fn ends(&self) -> bool {
        self.row.is_some() && !self.keeps(self.row)
    }
}

struct Scheduler<'a> {
    metadata: &'a dyn Metadata,
    frames: Vec<&'a Frame>,
    /// The filter or the sort that made each dimension that is not stored.
    made: HashMap<Dimension, &'a Frame>,
    /// The stored dimensions that are held as lists.
    cols: Vec<Dimension>,
    /// The fields that are read at each set of columns, but computed at another or stored.
    carried: HashMap<Dimension, Vec<Field>>,
    /// The reductions over rows that share a pass.
    together: Vec<Vec<&'a Frame>>,
    /// The small frames that are made: those of a statement, and the fields that a filter of the
    /// columns carries. `None` is one that is being made.
    values: RefCell<HashMap<Frame, Option<Columns>>>,
    lists: RefCell<HashMap<Dimension, Option<Lists>>>,
}

/// The fields of some columns as lists.
#[derive(Clone)]
struct Lists {
    columns: Columns,
    /// The place of each in the stored columns, and in every set between: the dimension that the
    /// index field points into, and its name.
    places: Vec<(Dimension, Name)>,
}

impl Lists {
    fn place(&self, into: &Dimension) -> &Name {
        let mut places = self.places.iter();
        let (_, name) = places
            .find(|(dimension, _)| dimension == into)
            .expect("it is a set these came from");
        name
    }
}

impl<'a> Scheduler<'a> {
    fn new(action: &'a Action, metadata: &'a dyn Metadata) -> Result<Scheduler<'a>> {
        let Action::Collect(result) = action;
        if result.fields().next().is_none() {
            return not_built(result, "returning a frame with no fields");
        }
        let is_index = |(_, ty): (_, &FieldType)| matches!(ty, FieldType::Index(_));
        if result.fields().any(is_index) {
            return not_built(result, "returning an index field");
        }
        let frames = action.frames();
        let mut stored: Vec<Dimension> = Vec::new();
        let mut scheduler = Scheduler {
            metadata,
            made: HashMap::new(),
            cols: vec![],
            carried: HashMap::new(),
            together: vec![],
            values: RefCell::default(),
            lists: RefCell::default(),
            frames,
        };
        for &frame in &scheduler.frames {
            match frame.kind() {
                FrameKind::Read { .. } => {
                    for dimension in frame.roles().values() {
                        if !stored.contains(dimension) {
                            stored.push(dimension.clone());
                        }
                    }
                }
                FrameKind::Compact { .. } | FrameKind::Sort { .. } => {
                    let (_, dimension) = frame.only_role()?;
                    scheduler.made.insert(dimension.clone(), frame);
                }
                FrameKind::Group { .. } => return not_built(frame, "grouping"),
                FrameKind::Lookup { .. } => return not_built(frame, "a lookup"),
                FrameKind::Index(_) => {}
            }
        }
        // Columns alone are the rows of a table.
        if stored.len() > 1 {
            stored.retain(|dimension| metadata.is_in_lists(dimension));
            scheduler.cols = stored;
        }
        scheduler.carry(action)?;
        scheduler.group()?;
        Ok(scheduler)
    }

    /// Find the fields that are read at each set of columns.
    fn carry(&mut self, action: &Action) -> Result<()> {
        let mut found: Vec<(Dimension, Field)> = Vec::new();
        for &frame in &self.frames {
            match frame.kind() {
                FrameKind::Read { .. } => {}
                FrameKind::Group { .. } | FrameKind::Lookup { .. } => {
                    unreachable!("they are not built")
                }
                FrameKind::Compact { of, .. } | FrameKind::Sort { of, .. } => {
                    let (_, over) = of.only_role()?;
                    let over = self.is_cols(over).then(|| (THIS.into(), over.clone()));
                    for need in self.needs(frame).into_values() {
                        found.extend(self.at_cols(over.as_ref(), need));
                    }
                }
                FrameKind::Index(_) => {
                    let form = self.form(frame)?;
                    for read in self.reads(frame, form.statement.outputs.iter().map(|o| &o.0))? {
                        found.extend(self.at_cols(form.col, read));
                    }
                }
            }
        }
        let Action::Collect(result) = action;
        for (name, _) in result.fields() {
            let read = whole(result, name);
            let col = self.role(result, true)?;
            found.extend(self.at_cols(col.as_ref(), read));
        }
        for (at, field) in found {
            let is_computed = matches!(field.0.kind(), FrameKind::Index(_));
            // From these columns down to those the field is over, where a computed one is made.
            let mut next = Some(at);
            while let Some(at) = next {
                let is_own = self.is_over(&field.0, &at);
                let carried = self.carried.entry(at.clone()).or_default();
                if (is_own && is_computed) || carried.contains(&field) {
                    break;
                }
                carried.push(field.clone());
                next = self.parent(&at).filter(|_| !is_own);
            }
        }
        Ok(())
    }

    fn at_cols(&self, col: Option<&(Name, Dimension)>, read: Field) -> Option<(Dimension, Field)> {
        let small = read.0.roles().len() == 1 && self.is_small(&read.0);
        let (_, at) = col?;
        small.then(|| (at.clone(), read))
    }

    /// Put reductions that have the same rows and as many passes below them in one pass. None of
    /// them can then need another's result.
    fn group(&mut self) -> Result<()> {
        type Key = (usize, Dimension, Option<Dimension>);
        let mut depths: HashMap<&Frame, usize> = HashMap::new();
        let mut groups: Vec<(Key, Vec<&'a Frame>)> = Vec::new();
        for &frame in &self.frames {
            let below = frame.inputs().into_iter().map(|input| depths[input]).max();
            let mut depth = below.unwrap_or(0);
            if let FrameKind::Index(_) = frame.kind() {
                let form = self.form(frame)?;
                if form.ends() {
                    let (_, row) = form.row.expect("it reduces the rows");
                    let key = (depth, row.clone(), form.col.map(|(_, col)| col.clone()));
                    match groups.iter_mut().find(|(other, _)| *other == key) {
                        Some((_, group)) => group.push(frame),
                        None => groups.push((key, vec![frame])),
                    }
                    depth += 1;
                }
            }
            depths.insert(frame, depth);
        }
        self.together = groups.into_iter().map(|(_, group)| group).collect();
        Ok(())
    }

    fn parent(&self, dimension: &Dimension) -> Option<Dimension> {
        let (of, _) = self.made.get(dimension)?.made_from()?;
        let (_, parent) = of.only_role().expect("it is made from one dimension");
        Some(parent.clone())
    }

    /// A set of columns, and those it came from.
    fn lineage(&self, cols: &Dimension) -> Vec<Dimension> {
        let from = |of: &Dimension| self.parent(of);
        std::iter::successors(Some(cols.clone()), from).collect()
    }

    /// The nearest set that both came from. There is one, since the columns of a dataset are one
    /// dimension.
    fn common(&self, a: &Dimension, b: &Dimension) -> Dimension {
        let of_b = self.lineage(b);
        let mut of_a = self.lineage(a).into_iter();
        of_a.find(|set| of_b.contains(set))
            .expect("they are columns of one dataset")
    }

    /// The stored dimension that these coordinates are from.
    fn stored(&self, dimension: &Dimension) -> Dimension {
        match self.parent(dimension) {
            Some(parent) => self.stored(&parent),
            None => dimension.clone(),
        }
    }

    fn is_cols(&self, dimension: &Dimension) -> bool {
        match self.parent(dimension) {
            Some(parent) => self.is_cols(&parent),
            None => self.cols.contains(dimension),
        }
    }

    fn is_small(&self, frame: &Frame) -> bool {
        frame
            .roles()
            .values()
            .all(|dimension| self.is_cols(dimension))
    }

    fn is_over(&self, frame: &Frame, dimension: &Dimension) -> bool {
        frame.roles().values().any(|other| other == dimension)
    }

    /// The one role of a frame that is over columns, or over rows.
    fn role(&self, frame: &Frame, cols: bool) -> Result<Option<(Name, Dimension)>> {
        let roles = frame.roles().iter();
        let mut roles = roles.filter(|(_, dimension)| self.is_cols(dimension) == cols);
        match (roles.next(), roles.next()) {
            (role, None) => Ok(role.map(|(role, dimension)| (role.clone(), dimension.clone()))),
            _ => not_built(frame, "a frame over two row or two column dimensions"),
        }
    }

    fn form<'f>(&self, frame: &'f Frame) -> Result<Form<'f>> {
        let FrameKind::Index(statement) = frame.kind() else {
            unreachable!("only a computed frame has a statement")
        };
        let [branch] = &statement.branches[..] else {
            return not_built(frame, "a statement with several branches");
        };
        let is_var = |at: &Subscript| matches!(at, Subscript::Var(_));
        if !branch.to.values().all(is_var) {
            return not_built(frame, "writing through an index field");
        }
        let is_index = |body: &Body| matches!(body, Body::Index(_));
        if branch.values.iter().any(is_index) {
            return not_built(frame, "computing an index field");
        }
        let (cols, rows): (Vec<_>, Vec<_>) =
            branch.vars.iter().partition(|(_, over)| self.is_cols(over));
        if rows.len() > 1 || cols.len() > 1 {
            return not_built(frame, "a statement over two row or two column variables");
        }
        Ok(Form {
            statement,
            row: rows.first().copied(),
            col: cols.first().copied(),
        })
    }

    /// What some outputs of a computed frame read.
    fn reads<'n>(
        &self,
        frame: &Frame,
        outputs: impl IntoIterator<Item = &'n Name>,
    ) -> Result<Vec<Field>> {
        let form = self.form(frame)?;
        let mut reads = Vec::new();
        for output in outputs {
            for field in form.body(output).fields_read() {
                reads.push(self.read(frame, &field)?);
            }
        }
        Ok(reads)
    }

    /// The field that a statement reads, where filters, sorts and frames that only copy it are taken
    /// out.
    /// Its place is then known: a statement has one variable over rows and one over columns.
    fn read(&self, frame: &Frame, field: &FieldRef) -> Result<Field> {
        let form = self.form(frame)?;
        let (cell, name) = Cell::of(form.branch(), &field.input).source(&field.field);
        if cell.at.values().any(|at| at.filtered().is_none()) {
            return not_built(frame, "a gather that is not a filter's or a sort's");
        }
        Ok((cell.frame, name))
    }

    /// What the condition of a filter reads, or what a sort is by.
    fn needs(&self, made: &Frame) -> BTreeMap<Name, Field> {
        let (of, _) = made.made_from().expect("a filter or a sort");
        let fields = made.made_by().into_iter().map(|name| {
            let field = whole(of, &name);
            (name, field)
        });
        fields.collect()
    }

    /// The filter or the sort of a relation that has what it needs, and what its index field is
    /// called.
    fn make(&self, made: &Frame, columns: &Columns) -> Result<(Scheduled, Name)> {
        let frame = &columns.frame;
        let needs = self.needs(made);
        let named = |name: &Name| columns.names[&needs[name]].clone();
        let index = unused(frame, "up");
        let new = match made.kind() {
            FrameKind::Compact { keep, .. } => {
                let keep = keep.rename(&|field| FieldRef::new(THIS, &named(&field.field)));
                frame.compact(&keep, &index)?
            }
            FrameKind::Sort { by, .. } => {
                let mut fields = frame.fields().iter();
                if fields.any(|field| !field.nested.is_empty()) {
                    return not_built(made, "a sort of rows that have entries");
                }
                let by: Vec<Name> = by.iter().map(named).collect();
                frame.sort(&by, &index)?
            }
            _ => unreachable!("only those two are made from one frame"),
        };
        Ok((new, index))
    }

    // The passes over the rows.

    /// The relation over some rows, with these fields and any that were needed on the way.
    fn relation(&self, over: &Dimension, wanted: Vec<Want>) -> Result<Columns> {
        let mut stored: Vec<Want> = Vec::new();
        let mut computed: Vec<(&Frame, Vec<Name>)> = Vec::new();
        let mut before: Vec<Want> = Vec::new();
        let mut open = wanted;
        while let Some(want) = open.pop() {
            let (frame, name) = &want.of;
            if !self.is_over(frame, over) {
                before.push(want);
                continue;
            }
            let FrameKind::Index(_) = frame.kind() else {
                if !stored.contains(&want) {
                    stored.push(want);
                }
                continue;
            };
            let known = computed.iter_mut().find(|(other, _)| *other == frame);
            let outputs = if let Some((_, outputs)) = known {
                outputs
            } else {
                let mut frames = self.frames.iter();
                let frame = frames.find(|other| **other == frame);
                computed.push((frame.expect("a frame of the action"), vec![]));
                &mut computed.last_mut().expect("it was pushed").1
            };
            if !outputs.contains(name) {
                outputs.push(name.clone());
                open.extend(self.wants(frame, [name])?);
            }
        }

        let mut columns = match self.made.get(over) {
            None => self.stored_rows(over, &stored)?,
            Some(made) => self.made_rows(made, before)?,
        };
        let order = |frame: &Frame| self.frames.iter().position(|other| *other == frame);
        computed.sort_by_key(|(frame, _)| order(frame));
        for (frame, mut outputs) in computed {
            in_order(frame, &mut outputs);
            let grown = self.compute(&[(frame, outputs)], Some(&columns), true)?;
            columns.frame = grown.frame;
            columns.names.extend(grown.names);
            columns.sets = grown.sets;
        }
        Ok(columns)
    }

    /// What some outputs need of the rows.
    fn wants<'n>(
        &self,
        frame: &Frame,
        outputs: impl IntoIterator<Item = &'n Name>,
    ) -> Result<Vec<Want>> {
        let form = self.form(frame)?;
        let reads = self.reads(frame, outputs)?.into_iter();
        reads
            .filter(|(frame, _)| !self.is_small(frame))
            .map(|read| self.want(read, form.col.map(|(_, cols)| cols)))
            .collect()
    }

    fn want(&self, of: Field, cols: Option<&Dimension>) -> Result<Want> {
        let varies = self.role(&of.0, true)?.is_some();
        Ok(Want {
            of,
            cols: cols.filter(|_| varies).cloned(),
        })
    }

    /// The rows that a filter or a sort makes.
    fn made_rows(&self, made: &Frame, mut wanted: Vec<Want>) -> Result<Columns> {
        let (of, _) = made.made_from().expect("a filter or a sort");
        let (_, parent) = of.only_role()?;
        for of in self.needs(made).into_values() {
            if self.is_small(&of.0) {
                return not_built(made, "a filter of rows by a value that is the same for all");
            }
            wanted.push(Want { of, cols: None });
        }
        let mut columns = self.relation(parent, wanted)?;
        if columns.frame.rows().is_none() {
            return not_built(made, ONLY_ENTRIES);
        }
        (columns.frame, _) = self.make(made, &columns)?;
        Ok(columns)
    }

    fn stored_rows(&self, over: &Dimension, wanted: &[Want]) -> Result<Columns> {
        let mut frames: Vec<&Frame> = Vec::new();
        for want in wanted {
            if !frames.contains(&&want.of.0) {
                frames.push(&want.of.0);
            }
        }
        // The entries list the rows only together with the columns.
        let rows = self.stored_over(over)?;
        if frames.is_empty() || (rows.roles().len() == 1 && !frames.contains(&rows)) {
            frames.push(rows);
        }
        frames.sort_by_key(|frame| frame.roles().len());
        let (role, _) = self.role(frames[0], false)?.expect("it is over the rows");
        let needed = wanted.iter().filter_map(|want| want.cols.clone());
        let read_at = needed.reduce(|a, b| self.common(&a, &b));
        let mut parts = Vec::new();
        let mut names = HashMap::new();
        let mut sets = Vec::new();
        for frame in frames {
            let mut fields = Vec::new();
            for want in wanted.iter().filter(|want| want.of.0 == *frame) {
                let name = &want.of.1;
                if !fields.contains(name) {
                    fields.push(name.clone());
                }
                names.insert(want.of.clone(), name.clone());
            }
            in_order(frame, &mut fields);
            let nested = match self.role(frame, true)? {
                Some((role, stored)) => {
                    let cols = read_at.clone().unwrap_or(stored);
                    let places = self.places(&cols)?;
                    if !sets.contains(&(cols.clone(), role.clone())) {
                        sets.push((cols, role.clone()));
                    }
                    vec![(role, places)]
                }
                None => vec![],
            };
            parts.push(ReadPart {
                frame: frame.clone(),
                fields,
                nested,
            });
        }
        Ok(Columns {
            frame: Scheduled::read(&[&role], parts)?,
            names,
            sets,
        })
    }

    /// The stored frame over the fewest dimensions that has these coordinates.
    fn stored_over(&self, dimension: &Dimension) -> Result<&'a Frame> {
        let stored = self.frames.iter().filter(|frame| {
            matches!(frame.kind(), FrameKind::Read { .. }) && self.is_over(frame, dimension)
        });
        let fewest = stored.min_by_key(|frame| frame.roles().len());
        Ok(fewest.expect("a stored dimension is read"))
    }

    fn places(&self, cols: &Dimension) -> Result<Places> {
        let of = self.metadata.coordinates(&self.stored(cols));
        if self.made.contains_key(cols) {
            let lists = self.lists(cols)?;
            return Ok(Places::At {
                field: lists.place(&self.stored(cols)).clone(),
                frame: lists.columns.frame,
                of,
            });
        }
        Ok(Places::Every(of))
    }

    // Statements.

    /// The outputs of some frames that are computed in one loop, from the rows if there are any. They
    /// are all over the same variables. If they grow the rows, the result has those too.
    fn compute(
        &self,
        frames: &[(&Frame, Vec<Name>)],
        rows: Option<&Columns>,
        grow: bool,
    ) -> Result<Columns> {
        let cols = self.form(frames[0].0)?.col.map(|(_, cols)| cols.clone());
        let mut inputs = Inputs::new(self, frames[0].0, rows, cols.as_ref())?;
        let mut outputs: Vec<ScheduledOutput<Expr>> = Vec::new();
        let mut names = HashMap::new();
        // The role of these columns in the rows, if there are entries at them now.
        let mut sets = rows
            .filter(|_| grow)
            .map_or(vec![], |rows| rows.sets.clone());
        let role_of = |sets: &[(Dimension, Name)]| {
            let mut sets = sets.iter();
            let (_, role) = sets.find(|(set, _)| Some(set) == cols.as_ref())?;
            Some(role.clone())
        };
        for (frame, wanted) in frames {
            let form = self.form(frame)?;
            for name in wanted {
                let mut reads = HashMap::new();
                for field in form.body(name).fields_read() {
                    let read = self.read(frame, &field)?;
                    reads.insert(field, inputs.field(&read)?);
                }
                let renamed = |expr: &TypedExpr| expr.rename(&|field| reads[field].clone());
                let Body::Term(term) = form.body(name) else {
                    unreachable!("an index field is not built")
                };
                let mut taken: Vec<&Name> = outputs.iter().map(|output| &output.name).collect();
                let none = [];
                let known = rows.filter(|_| grow).map(|rows| &rows.frame);
                taken.extend(
                    known
                        .map_or(&none[..], |frame| frame.fields())
                        .iter()
                        .map(|f| &f.name),
                );
                let column = unused_name(&taken, name);
                let outputs_of = &form.statement.outputs;
                let aggregator = outputs_of.iter().find(|(other, _)| other == name);
                names.insert(((*frame).clone(), name.clone()), column.clone());
                outputs.push(ScheduledOutput {
                    name: column,
                    nested: match (&inputs.col, &cols) {
                        (Some((var, _)), Some(cols)) if form.keeps(form.col) => {
                            let role = role_of(&sets).unwrap_or_else(|| {
                                let taken: Vec<&Name> = sets.iter().map(|(_, role)| role).collect();
                                let role = unused_name(&taken, cols.label());
                                sets.push((cols.clone(), role.clone()));
                                role
                            });
                            vec![(role, var.clone())]
                        }
                        _ => vec![],
                    },
                    aggregator: aggregator.and_then(|(_, aggregator)| aggregator.clone()),
                    body: Body::Term(Term {
                        args: term.args.iter().map(renamed).collect(),
                        weight: term.weight.as_ref().map(renamed),
                    }),
                });
            }
        }
        let top = inputs.row.iter().filter(|_| grow);
        let top = top.map(|(var, _)| (var.clone(), var.clone())).collect();
        let extends = grow.then(|| ROWS.into());
        let frame = inputs.statement(extends, top, outputs)?;
        Ok(Columns { frame, names, sets })
    }

    // Small frames.

    /// The small frame that has a computed frame's fields.
    fn value(&self, frame: &Frame) -> Result<Columns> {
        if let Some(known) = self.values.borrow().get(frame) {
            return match known {
                Some(columns) => Ok(columns.clone()),
                None => not_built(
                    frame,
                    "a value that is needed to filter what it is made from",
                ),
            };
        }
        let form = self.form(frame)?;
        let alone = vec![frame];
        let mut groups = self.together.iter();
        let group = groups
            .find(|group| group.contains(&frame))
            .unwrap_or(&alone);
        let mut making = self.values.borrow_mut();
        making.extend(group.iter().map(|&frame| (frame.clone(), None)));
        drop(making);

        let every =
            |frame: &Frame| -> Vec<Name> { frame.fields().map(|(name, _)| name.clone()).collect() };
        let frames: Vec<(&Frame, Vec<Name>)> =
            group.iter().map(|frame| (*frame, every(frame))).collect();
        let rows = match form.row {
            Some((_, over)) => {
                let mut wanted = Vec::new();
                for (frame, outputs) in &frames {
                    wanted.extend(self.wants(frame, outputs)?);
                }
                Some(self.relation(over, wanted)?)
            }
            None => None,
        };
        let mut columns = self.compute(&frames, rows.as_ref(), false)?;
        columns.frame = columns.frame.materialize();
        let mut values = self.values.borrow_mut();
        values.extend(
            group
                .iter()
                .map(|&frame| (frame.clone(), Some(columns.clone()))),
        );
        Ok(columns)
    }

    /// The small frame that has a field at some columns.
    fn small(&self, field: &Field, cols: Option<&Dimension>) -> Result<Columns> {
        let (frame, _) = field;
        let is_computed = matches!(frame.kind(), FrameKind::Index(_));
        match (frame.only_role(), cols) {
            (Ok((_, own)), Some(cols)) if !is_computed || own != cols => {
                Ok(self.lists(cols)?.columns)
            }
            _ if is_computed => self.value(frame),
            _ => not_built(frame, "a stored frame over no dimension"),
        }
    }

    /// The fields that are carried to some columns, as lists.
    fn lists(&self, cols: &Dimension) -> Result<Lists> {
        let stored = self.stored_over_of(cols)?;
        if let Some(known) = self.lists.borrow().get(cols) {
            return match known {
                Some(lists) => Ok(lists.clone()),
                None => not_built(stored, "a filter of columns that needs its own result"),
            };
        }
        self.lists.borrow_mut().insert(cols.clone(), None);
        let none = Vec::new();
        let carried = self.carried.get(cols).unwrap_or(&none);

        let (rows, places) = match self.made.get(cols) {
            None => (self.stored_cols(cols, carried)?, vec![]),
            Some(made) => self.made_cols(made, carried)?,
        };
        let top = &rows.frame.top()[0];
        let var = top.role.clone();
        let mut names = HashMap::new();
        let mut outputs = Vec::new();
        for field in carried {
            let name = &rows.names[field];
            names.insert(field.clone(), name.clone());
            let value = Body::Term(Term {
                args: vec![Expr::field(ROWS, name)],
                weight: None,
            });
            outputs.push((name.clone(), value));
        }
        let mut places: Vec<_> = places
            .into_iter()
            .map(|(into, place)| (into, Subscript::Through(FieldRef::new(ROWS, &place))))
            .collect();
        if places.is_empty() {
            places.push((cols.clone(), Subscript::Var(var.clone())));
        }
        let mut names_of_places = Vec::new();
        for (into, place) in places {
            let taken: Vec<&Name> = outputs.iter().map(|(name, _)| name).collect();
            let at = unused_name(&taken, "at");
            names_of_places.push((into, at.clone()));
            outputs.push((at, Body::Index(place)));
        }
        let nested = vec![(var.clone(), var.clone())];
        let outputs = outputs.into_iter().map(|(name, body)| ScheduledOutput {
            name,
            nested: nested.clone(),
            aggregator: None,
            body,
        });
        let packed = Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vec![(var.clone(), top.dimension.clone())],
            inputs: vec![ScheduledInput {
                name: ROWS.into(),
                frame: rows.frame.clone(),
                at: [(var.clone(), Subscript::Var(var.clone()))].into(),
            }],
            top: vec![],
            outputs: outputs.collect(),
        })?;
        let lists = Lists {
            columns: Columns {
                frame: packed.materialize(),
                names,
                sets: vec![],
            },
            places: names_of_places,
        };
        self.lists
            .borrow_mut()
            .insert(cols.clone(), Some(lists.clone()));
        Ok(lists)
    }

    fn stored_over_of(&self, dimension: &Dimension) -> Result<&'a Frame> {
        match self.parent(dimension) {
            Some(parent) => self.stored_over_of(&parent),
            None => self.stored_over(dimension),
        }
    }

    /// Stored columns, one to a row.
    fn stored_cols(&self, cols: &Dimension, fields: &[Field]) -> Result<Columns> {
        let mut parts: Vec<ReadPart> = Vec::new();
        for (frame, name) in fields {
            let known = parts.iter_mut().find(|part| part.frame == *frame);
            match known {
                Some(part) => part.fields.push(name.clone()),
                None => parts.push(ReadPart {
                    frame: frame.clone(),
                    fields: vec![name.clone()],
                    nested: vec![],
                }),
            }
        }
        if parts.is_empty() {
            let frame = self.stored_over(cols)?;
            if !self.is_small(frame) {
                return not_built(frame, ONLY_ENTRIES);
            }
            parts.push(ReadPart {
                frame: frame.clone(),
                fields: vec![],
                nested: vec![],
            });
        }
        let (role, _) = parts[0].frame.only_role()?;
        let role = role.clone();
        Ok(Columns {
            frame: Scheduled::read(&[&role], parts)?,
            names: fields
                .iter()
                .map(|field| (field.clone(), field.1.clone()))
                .collect(),
            sets: vec![],
        })
    }

    /// The columns that a filter or a sort makes, one to a row, and an index field into each set that
    /// they came from.
    fn made_cols(
        &self,
        made: &Frame,
        carried: &[Field],
    ) -> Result<(Columns, Vec<(Dimension, Name)>)> {
        let (of, _) = made.made_from().expect("a filter or a sort");
        let (_, parent) = of.only_role()?;
        let mut fields = carried.to_vec();
        for field in self.needs(made).into_values() {
            if !fields.contains(&field) {
                fields.push(field);
            }
        }
        let is_stored = |(frame, _): &Field| matches!(frame.kind(), FrameKind::Read { .. });
        let from_storage = !self.made.contains_key(parent) && fields.iter().all(is_stored);
        let (mut columns, mut places) = if from_storage {
            (self.stored_cols(parent, &fields)?, vec![])
        } else {
            self.opened(parent, &fields)?
        };
        let index;
        (columns.frame, index) = self.make(made, &columns)?;
        places.push((parent.clone(), index));
        Ok((columns, places))
    }

    /// Fields of small frames over some columns, one column to a row, and an index field into each set
    /// that they came from.
    fn opened(
        &self,
        cols: &Dimension,
        fields: &[Field],
    ) -> Result<(Columns, Vec<(Dimension, Name)>)> {
        let mut inputs = Inputs::new(self, self.stored_over_of(cols)?, None, Some(cols))?;
        let mut outputs: Vec<ScheduledOutput<Expr>> = Vec::new();
        let mut names = HashMap::new();
        let output = |name: &Name, body| ScheduledOutput {
            name: name.clone(),
            nested: vec![],
            aggregator: None,
            body,
        };
        for field in fields {
            let taken: Vec<&Name> = outputs.iter().map(|output| &output.name).collect();
            let name = unused_name(&taken, &field.1);
            let value = Expr::Field(inputs.small(field)?);
            outputs.push(output(
                &name,
                Body::Term(Term {
                    args: vec![value],
                    weight: None,
                }),
            ));
            names.insert(field.clone(), name);
        }
        let lists = self.lists(cols)?;
        let of_lists = inputs.add(&lists.columns.frame);
        let mut places = Vec::new();
        for (into, at) in lists.places.iter().filter(|(into, _)| into != cols) {
            let taken: Vec<&Name> = outputs.iter().map(|output| &output.name).collect();
            let place = unused_name(&taken, "at");
            let through = Subscript::Through(FieldRef::new(&of_lists, at));
            outputs.push(output(&place, Body::Index(through)));
            places.push((into.clone(), place));
        }
        let top = inputs.col.iter();
        let top = top.map(|(var, _)| (var.clone(), var.clone())).collect();
        let frame = inputs.statement(None, top, outputs)?;
        let columns = Columns {
            frame,
            names,
            sets: vec![],
        };
        Ok((columns, places))
    }

    // The result.

    fn result(&self, action: &Action) -> Result<Scheduled> {
        let Action::Collect(result) = action;
        let (row, col) = (self.role(result, false)?, self.role(result, true)?);
        let cols = col.as_ref().map(|(_, cols)| cols);
        let rows = match &row {
            Some((_, over)) => {
                let fields = result.fields();
                let wanted = fields.map(|(name, _)| self.want(whole(result, name), cols));
                Some(self.relation(over, wanted.collect::<Result<_>>()?)?)
            }
            None => None,
        };
        let mut inputs = Inputs::new(self, result, rows.as_ref(), cols)?;
        let mut outputs = Vec::new();
        for (name, _) in result.fields() {
            let read = inputs.field(&whole(result, name))?;
            outputs.push(ScheduledOutput {
                name: name.clone(),
                // With rows, the columns stay in lists.
                nested: match (&row, &col, &inputs.col) {
                    (Some(_), Some((role, _)), Some((var, _))) => vec![(role.clone(), var.clone())],
                    _ => vec![],
                },
                aggregator: None,
                body: Body::Term(Term {
                    args: vec![Expr::Field(read)],
                    weight: None,
                }),
            });
        }
        let top = match (&row, &col, &inputs.row, &inputs.col) {
            (Some((role, _)), _, Some((var, _)), _)
            | (None, Some((role, _)), _, Some((var, _))) => {
                vec![(role.clone(), var.clone())]
            }
            _ => vec![],
        };
        inputs.statement(None, top, outputs)
    }
}

/// A field of a frame, where filters, sorts and frames that only copy it are taken out.
fn whole(frame: &Frame, field: &Name) -> Field {
    let roles = frame.roles().keys();
    let cell = Cell {
        frame: frame.clone(),
        at: roles
            .map(|role| (role.clone(), Place::Var(role.clone())))
            .collect(),
    };
    let (cell, name) = cell.source(field);
    (cell.frame, name)
}

const ONLY_ENTRIES: &str = "a dimension that only the entries list";

/// Put some fields of a frame in the order it has them.
fn in_order(frame: &Frame, fields: &mut [Name]) {
    fields.sort_by_key(|name| frame.fields().position(|(other, _)| other == name));
}

/// What a statement calls the relation it is over.
const ROWS: &str = "F";

/// The inputs of a scheduled statement as it is built: a relation over the rows, and small frames.
/// A variable is called by the role it has there.
struct Inputs<'s, 'a> {
    scheduler: &'s Scheduler<'a>,
    /// The frame it is for.
    of: &'s Frame,
    rows: Option<&'s Columns>,
    row: Option<(Name, Dimension)>,
    /// The scheduled dimension, and the unscheduled one.
    col: Option<(Name, Dimension)>,
    cols: Option<&'s Dimension>,
    inputs: Vec<ScheduledInput>,
    /// The sets of columns that entries are gathered from.
    gathered: Vec<Dimension>,
}

impl<'s, 'a> Inputs<'s, 'a> {
    fn new(
        scheduler: &'s Scheduler<'a>,
        of: &'s Frame,
        rows: Option<&'s Columns>,
        cols: Option<&'s Dimension>,
    ) -> Result<Inputs<'s, 'a>> {
        let row = rows.map(|rows| {
            let top = &rows.frame.top()[0];
            (top.role.clone(), top.dimension.clone())
        });
        let col = match cols {
            None => None,
            Some(cols) => {
                let taken: Vec<&Name> = row.iter().map(|(name, _)| name).collect();
                let name = unused_name(&taken, cols.label());
                // A filter or a sort makes a new dimension when it is scheduled.
                let dimension = if scheduler.made.contains_key(cols) {
                    let lists = scheduler.lists(cols)?;
                    lists.columns.frame.fields()[0].nested[0].1.clone()
                } else {
                    cols.clone()
                };
                Some((name, dimension))
            }
        };
        let mut inputs = Inputs {
            scheduler,
            of,
            rows,
            row,
            col,
            cols,
            inputs: vec![],
            gathered: vec![],
        };
        if let Some(rows) = rows {
            let mut input = inputs.input(ROWS.into(), &rows.frame);
            let (var, _) = inputs.row.as_ref().expect("there are rows");
            input.at.insert(var.clone(), Subscript::Var(var.clone()));
            inputs.inputs.push(input);
        }
        Ok(inputs)
    }

    /// A frame with its lists read at the column variable.
    fn input(&self, name: Name, frame: &Scheduled) -> ScheduledInput {
        let nested = frame.fields().iter().flat_map(|field| &field.nested);
        let at = nested.filter_map(|(role, dimension)| {
            let (var, cols) = self.col.as_ref()?;
            (dimension == cols).then(|| (role.clone(), Subscript::Var(var.clone())))
        });
        ScheduledInput {
            name,
            frame: frame.clone(),
            at: at.collect(),
        }
    }

    fn add(&mut self, frame: &Scheduled) -> Name {
        if let Some(input) = self.inputs.iter().find(|input| input.frame == *frame) {
            return input.name.clone();
        }
        let name = Name::from(format!("V{}", self.inputs.len()));
        let input = self.input(name.clone(), frame);
        self.inputs.push(input);
        name
    }

    fn field(&mut self, read: &Field) -> Result<FieldRef> {
        match self.rows {
            Some(rows) if !self.scheduler.is_small(&read.0) => {
                let name = &rows.names[read];
                let field = rows.frame.field(name).expect("it has the field");
                if let [(role, _)] = &field.nested[..] {
                    let mut sets = rows.sets.iter();
                    let (set, _) = sets.find(|(_, other)| other == role).expect("its columns");
                    if Some(set) != self.cols && !self.gathered.contains(set) {
                        self.gather(set, role)?;
                    }
                }
                Ok(FieldRef::new(ROWS, name))
            }
            _ => self.small(read),
        }
    }

    /// Read the entries that the rows have at a set of columns at those of the statement, which came
    /// from it.
    fn gather(&mut self, set: &Dimension, role: &Name) -> Result<()> {
        let cols = self.cols.expect("only these have entries");
        let lists = self.scheduler.lists(cols)?;
        let input = self.add(&lists.columns.frame);
        let through = Subscript::Through(FieldRef::new(&input, lists.place(set)));
        self.inputs[0].at.insert(role.clone(), through);
        self.gathered.push(set.clone());
        Ok(())
    }

    fn small(&mut self, field: &Field) -> Result<FieldRef> {
        let columns = self.scheduler.small(field, self.cols)?;
        let input = self.add(&columns.frame);
        Ok(FieldRef::new(&input, &columns.names[field]))
    }

    fn statement(
        mut self,
        extends: Option<Name>,
        top: Vec<(Name, Name)>,
        outputs: Vec<ScheduledOutput<Expr>>,
    ) -> Result<Scheduled> {
        if let (Some((var, _)), Some(cols)) = (&self.col, self.cols) {
            let lists = |input: &ScheduledInput| {
                input
                    .at
                    .values()
                    .any(|at| *at == Subscript::Var(var.clone()))
            };
            if !self.inputs.iter().any(lists) {
                let lists = self.scheduler.lists(cols)?;
                self.add(&lists.columns.frame);
            }
        }
        if let Some(rows) = self.rows
            && rows.frame.rows().is_none()
        {
            // The rows are then known from a field that can be read, at the columns there are here.
            let at = &self.inputs[0].at;
            let can_read =
                |nested: &[(Name, Dimension)]| nested.iter().all(|(role, _)| at.contains_key(role));
            if !rows
                .frame
                .fields()
                .iter()
                .any(|field| can_read(&field.nested))
            {
                return not_built(self.of, ONLY_ENTRIES);
            }
        }
        let vars = self.row.into_iter().chain(self.col).collect();
        Ok(Scheduled::statement(ScheduledStatement {
            extends,
            vars,
            inputs: self.inputs,
            top,
            outputs,
        })?)
    }
}

/// A name that no column of the frame has.
fn unused(frame: &Scheduled, name: &str) -> Name {
    let columns = frame.fields().iter().map(|field| &field.name);
    let taken: Vec<&Name> = columns
        .chain(frame.top().iter().map(|top| &top.role))
        .collect();
    unused_name(&taken, name)
}

fn unused_name(taken: &[&Name], name: &str) -> Name {
    let is_taken = |name: &str| taken.iter().any(|other| ***other == *name);
    let mut unused = name.to_string();
    let mut i = 1;
    while is_taken(&unused) {
        i += 1;
        unused = format!("{name}_{i}");
    }
    unused.into()
}
