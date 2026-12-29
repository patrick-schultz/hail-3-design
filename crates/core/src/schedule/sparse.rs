//! The schedule for entries that are stored in strips and stay lists of the places that have one.
//!
//! There are three relations, and each statement adds what it computes to one of them:
//!
//! - The rows of each strip, as lists. What is reduced from the entries of a row is one more list.
//! - The entries of each strip and column. They are computed again for each pass that needs them.
//! - The columns. What is reduced from the entries of a column is one relation, which is joined to these.
//!
//! The reference data has a relation of its own, with the runs of each strip and column. What is reduced from
//! it is one more that is joined to the columns.
//!
//! ```text
//! S [strip][r]                            the rows
//! V [strip, c][sparse r]                  the entries
//! S1 = S + { x[strip][r] <- … }           a pass over V next to S
//! F [c] = { y[c] <- … }                   another, next to S1
//! B [strip, c][sparse p : run]            the reference data
//! G [c] = { z[c] <- …  weight bp(p) }     a pass over B
//! C1 = C + { y[c] = F.y[c] else fill, z[c] = G.z[c] else fill }
//! ```
//!
//! What is reduced from the reference data to intervals of the genome is over those and the columns, which is in
//! the child `intervals`.
//!
//! Not built yet: filters, sorts and groups; lookups, but of the points of the genome in intervals; reference
//! data but to reduce it; an entry computed from a field of its row or its column; a reduction of rows, or of
//! columns, alone; returning entries; and a reduction to one value.

mod intervals;

use std::collections::HashMap;

use self::intervals::Intervals;
use super::{
    Field, Limits, Metadata, ROWS, Result, copy, in_order, in_strips, is_read, line, not_built,
    whole,
};
use crate::aggregators;
use crate::expr::{Expr, FieldRef, TypedExpr};
use crate::frames::{
    Action, Body, Cell, Dimension, Frame, FrameKind, Place, Places, ReadPart, Scheduled,
    ScheduledBody, ScheduledInput, ScheduledOutput, ScheduledStatement, ScheduledSubscript,
    Statement, Subscript, Target, Term,
};
use crate::layout::{Coord, Level};
use crate::types::{Name, unused_name};

/// What a statement calls the entries.
const ENTRIES: &str = "V";
/// What a statement over the columns calls what was reduced from the entries, and from the reference data.
const REDUCED: [&str; 2] = ["R", "B"];

/// Entries that are stored in strips.
pub(super) struct Entries {
    col: Dimension,
    /// With the rows, or the genome.
    calls: Option<(Frame, Dimension)>,
    blocks: Option<(Frame, Dimension)>,
    /// What the points of the genome are looked up in.
    intervals: Option<Intervals>,
}

/// The entries that an action reads where they are, and not to make dense ones of them.
pub(super) fn entries(action: &Action, metadata: &dyn Metadata) -> Option<Entries> {
    let frames = action.frames();
    let is_stored = |frame: &Frame| {
        let is_read = matches!(frame.kind(), FrameKind::Read { .. }) && frame.roles().len() == 2;
        is_read && metadata.strips(frame).is_some()
    };
    let is_plain = frames.iter().any(|frame| match frame.kind() {
        FrameKind::Index(statement) => match &statement.branches[..] {
            [branch] => branch.inputs.iter().any(|input| is_stored(&input.frame)),
            _ => false,
        },
        _ => false,
    });
    if !is_plain {
        return None;
    }
    let of = |wanted: Coord| {
        let mut stored = frames.iter().filter(|frame| is_stored(frame));
        stored.find_map(|&frame| {
            let (layout, _) = metadata.strips(frame)?;
            let mut nested = layout.fields.iter().flat_map(|field| &field.nested);
            let (along, _) = nested.find(|(_, level)| *level == Level::Sparse(wanted.clone()))?;
            let (col, _) = layout.top.get(1)?;
            let roles = frame.roles();
            Some((frame.clone(), roles[along].clone(), roles[col].clone()))
        })
    };
    let [calls, blocks] = [Coord::Flat, Coord::Run].map(of);
    let (_, _, col) = calls.as_ref().or(blocks.as_ref())?;
    Some(Entries {
        col: col.clone(),
        calls: calls.map(|(frame, row, _)| (frame, row)),
        blocks: blocks.map(|(frame, genome, _)| (frame, genome)),
        intervals: frames.iter().find_map(|frame| Intervals::of(frame)),
    })
}

/// What a frame has a value for each of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Over {
    Rows,
    Cols,
    Entries,
    /// The genome and the columns.
    Blocks,
    /// Intervals of the genome.
    Intervals,
    /// Those and the columns.
    Groups,
}

/// A field that is computed, with what it reads.
struct Computed<'a> {
    of: Field,
    statement: &'a Statement,
    /// Whether it is reduced from the entries.
    is_reduced: bool,
    reads: HashMap<FieldRef, Field>,
}

impl Computed<'_> {
    fn is_ready(&self, known: &HashMap<Field, Name>) -> bool {
        self.reads.values().all(|field| known.contains_key(field))
    }

    /// Its line, with each field that it reads as `at` says.
    fn line(
        &self,
        name: Name,
        nested: Vec<(Name, Name)>,
        at: &dyn Fn(&Field) -> FieldRef,
    ) -> ScheduledOutput<Expr> {
        let (body, aggregator) = line(self.statement, &self.of.1);
        let Body::Term(term) = body else {
            unreachable!("an index field is an error before this")
        };
        let renamed = |expr: &TypedExpr| expr.rename(&|field| at(&self.reads[field]));
        ScheduledOutput {
            name,
            nested,
            aggregator: aggregator.cloned(),
            body: ScheduledBody::Term(Term {
                args: term.args.iter().map(renamed).collect(),
                weight: term.weight.as_ref().map(renamed),
                measure: term.measure.clone(),
            }),
        }
    }
}

/// A scheduled frame that grows, and what it calls each field.
#[derive(Clone)]
struct Relation {
    frame: Scheduled,
    names: HashMap<Field, Name>,
}

struct Sparse<'a> {
    metadata: &'a dyn Metadata,
    limits: Limits,
    result: &'a Frame,
    frames: Vec<&'a Frame>,
    entries: &'a Entries,
}

pub(super) fn schedule(
    action: &Action,
    entries: &Entries,
    metadata: &dyn Metadata,
    limits: Limits,
) -> Result<Scheduled> {
    let Action::Collect(result) = action;
    let sparse = Sparse {
        metadata,
        limits,
        result,
        frames: action.frames(),
        entries,
    };
    sparse.result()
}

impl<'a> Sparse<'a> {
    fn over(&self, frame: &Frame) -> Result<Over> {
        let is_over = |over: &Dimension| frame.roles().values().any(|dimension| dimension == over);
        let is_along =
            |of: &Option<(Frame, Dimension)>| of.as_ref().is_some_and(|(_, over)| is_over(over));
        let (rows, cols) = (is_along(&self.entries.calls), is_over(&self.entries.col));
        let intervals = self.entries.intervals.as_ref();
        if intervals.is_some_and(|intervals| is_over(&intervals.over)) {
            match (cols, frame.roles().len()) {
                (false, 1) => return Ok(Over::Intervals),
                (true, 2) => return Ok(Over::Groups),
                _ => {}
            }
        }
        match (rows, cols, frame.roles().len()) {
            (true, true, 2) => Ok(Over::Entries),
            (true, false, 1) => Ok(Over::Rows),
            (false, true, 1) => Ok(Over::Cols),
            (false, true, 2) if is_along(&self.entries.blocks) => Ok(Over::Blocks),
            _ => not_built(
                frame,
                "entries that stay sparse next to a frame over something else",
            ),
        }
    }

    /// The stored fields and the computed ones that some need, those too. Each is after what it reads.
    fn needed(&self, wanted: Vec<Field>) -> Result<(Vec<Field>, Vec<Computed<'a>>)> {
        let mut stored: Vec<Field> = Vec::new();
        let mut computed: Vec<Computed> = Vec::new();
        let mut open = wanted;
        while let Some(field) = open.pop() {
            if stored.contains(&field) || computed.iter().any(|known| known.of == field) {
                continue;
            }
            if is_read(&field) {
                let one = match self.over(&field.0)? {
                    Over::Entries => &self.entries.calls,
                    Over::Blocks => &self.entries.blocks,
                    Over::Rows | Over::Cols | Over::Intervals | Over::Groups => &None,
                };
                if one.as_ref().is_some_and(|(frame, _)| *frame != field.0) {
                    return not_built(&field.0, "two frames of entries that stay sparse");
                }
                stored.push(field);
                continue;
            }
            let one = self.computed(field)?;
            open.extend(one.reads.values().cloned());
            computed.push(one);
        }
        let place = |(frame, name): &Field| {
            let of_frame = self.frames.iter().position(|other| *other == frame);
            (
                of_frame,
                frame.fields().position(|(other, _)| other == name),
            )
        };
        stored.sort_by_key(place);
        computed.sort_by_key(|one| place(&one.of));
        Ok((stored, computed))
    }

    fn computed(&self, of: Field) -> Result<Computed<'a>> {
        let mut frames = self.frames.iter();
        let frame = frames.find(|frame| ***frame == of.0);
        let frame = *frame.expect("a frame of the action");
        let FrameKind::Index(statement) = frame.kind() else {
            return not_built(frame, "this next to entries that stay sparse");
        };
        let [branch] = &statement.branches[..] else {
            return not_built(frame, "several branches next to entries that stay sparse");
        };
        let own = self.over(frame)?;
        let is_reduced = statement.outputs.iter().any(|(_, by)| by.is_some());
        let is_group = |at: &Subscript| match &self.entries.intervals {
            Some(intervals) => own == Over::Groups && intervals.is_at(statement, at),
            None => false,
        };
        let is_plain = |at: &Subscript| matches!(at, Subscript::Var(_)) || is_group(at);
        if !branch.to.values().all(is_plain) {
            return not_built(
                frame,
                "writing through an index field, of entries that stay sparse",
            );
        }
        let mut over: Vec<&Dimension> = branch.vars.iter().map(|(_, over)| over).collect();
        let along = [&self.entries.calls, &self.entries.blocks];
        let along = along.into_iter().flatten().map(|(_, along)| along);
        let along = along.chain(
            self.entries
                .intervals
                .iter()
                .map(|intervals| &intervals.over),
        );
        let known: Vec<&Dimension> = along.chain([&self.entries.col]).collect();
        over.retain(|over| !known.contains(over));
        if !over.is_empty() || branch.vars.len() > 2 {
            return not_built(
                frame,
                "entries that stay sparse at two variables over one dimension",
            );
        }
        let (body, aggregator) = line(statement, &of.1);
        let Body::Term(term) = body else {
            return not_built(
                frame,
                "computing an index field of entries that stay sparse",
            );
        };
        if aggregator.is_some() != is_reduced {
            return not_built(frame, "an aggregator that reduces nothing");
        }
        if let Some(name) = aggregator {
            let types: Vec<_> = term.args.iter().map(|arg| arg.ty().clone()).collect();
            let aggregator = aggregators::resolve(name, &types);
            let aggregator = aggregator.expect("the type checker found the aggregator");
            if !aggregator.properties().commutative {
                let form = "an aggregator that depends on the order of its input";
                return not_built(frame, form);
            }
        }
        let mut reads = HashMap::new();
        for field in body.fields_read() {
            let (cell, name) = Cell::of(branch, &field.input).found(&field.field);
            if !cell.at.values().all(|at| matches!(at, Place::Var(_))) {
                return not_built(frame, "a gather next to entries that stay sparse");
            }
            let read = self.over(&cell.frame)?;
            let form = match (own, is_reduced, read) {
                (Over::Rows, false, Over::Rows)
                | (Over::Cols, false, Over::Cols)
                | (Over::Entries, false, Over::Entries)
                | (Over::Rows | Over::Cols, true, Over::Entries | Over::Rows)
                | (Over::Intervals, false, Over::Intervals)
                | (Over::Groups, false, Over::Groups | Over::Intervals)
                | (Over::Cols | Over::Groups, true, Over::Blocks) => None,
                (_, _, Over::Blocks) => Some("this of reference data that stays in runs"),
                (_, true, Over::Cols) => Some("a reduction that reads a field of the columns"),
                (Over::Groups | Over::Intervals, ..) | (_, _, Over::Groups | Over::Intervals) => {
                    Some("this next to what is reduced to intervals")
                }
                _ => Some("an entry computed from a field of its row or its column"),
            };
            if let Some(form) = form {
                return not_built(frame, form);
            }
            reads.insert(field, (cell.frame, name));
        }
        Ok(Computed {
            of,
            statement,
            is_reduced,
            reads,
        })
    }

    /// The fields of the result.
    fn wanted(&self) -> Vec<Field> {
        let names = self.result.fields().map(|(name, _)| name);
        names.map(|name| whole(self.result, name)).collect()
    }

    fn result(&self) -> Result<Scheduled> {
        let fields = self.wanted();
        if fields.is_empty() {
            return not_built(self.result, "returning a frame with no fields");
        }
        let (stored, computed) = self.needed(fields.clone())?;
        let over_of = |field: &Field| self.over(&field.0).expect("it was looked at above");
        let stored_of = [Over::Entries, Over::Blocks, Over::Rows, Over::Cols].map(|over| {
            let own = stored.iter().filter(|field| over_of(field) == over);
            own.cloned().collect::<Vec<Field>>()
        });
        let of_table = stored
            .iter()
            .filter(|field| over_of(field) == Over::Intervals);
        let of_table: Vec<Field> = of_table.cloned().collect();
        let (mut entries, mut rows, mut cols, mut groups) = (vec![], vec![], vec![], vec![]);
        for one in computed {
            match over_of(&one.of) {
                Over::Entries => entries.push(one),
                Over::Rows => rows.push(one),
                Over::Cols => cols.push(one),
                Over::Intervals | Over::Groups => groups.push(one),
                Over::Blocks => unreachable!("nothing is computed at each point"),
            }
        }
        let [of_entries, of_blocks, of_rows, of_cols] = stored_of;
        let calls = &self.entries.calls;
        let calls = calls
            .as_ref()
            .map(|(frame, _)| self.entries(frame, of_entries, entries));
        let entries = calls.transpose()?;
        let blocks = match &self.entries.blocks {
            Some((frame, _)) if cols.iter().chain(&groups).any(|one| self.is_of_blocks(one)) => {
                Some(self.entries(frame, of_blocks, vec![])?)
            }
            _ => None,
        };
        // What is read of the rows once they have all that they get.
        let later = cols.iter().flat_map(|one| one.reads.values());
        let later = later
            .chain(&fields)
            .filter(|field| over_of(field) == Over::Rows);
        let later: Vec<&Field> = later.collect();
        let rows = match later.is_empty() {
            true => None,
            false => {
                let entries = entries.as_ref().expect("something is over the rows");
                Some(self.rows(of_rows, rows, &later, entries)?)
            }
        };
        match self.over(self.result)? {
            Over::Intervals => not_built(self.result, "returning the intervals alone"),
            Over::Groups => match &blocks {
                Some(blocks) => self.only(self.groups(of_table, groups, blocks)?, &fields),
                None => not_built(self.result, "intervals that nothing is reduced to"),
            },
            Over::Entries | Over::Blocks => {
                not_built(self.result, "returning entries that stay sparse")
            }
            Over::Rows => self.open(&rows.expect("they are needed"), &fields),
            Over::Cols => {
                let cols = self.cols(
                    of_cols,
                    cols,
                    &fields,
                    [entries.as_ref(), blocks.as_ref()],
                    rows.as_ref(),
                )?;
                self.only(cols, &fields)
            }
        }
    }

    /// Whether a line goes over the reference data, and not over the calls.
    fn is_of_blocks(&self, one: &Computed) -> bool {
        let mut vars = one.statement.branches[0].vars.iter();
        let blocks = self.entries.blocks.as_ref();
        blocks.is_some_and(|(_, genome)| vars.any(|(_, over)| over == genome))
    }

    /// The entries of each strip and column, with those that are computed from them.
    fn entries(
        &self,
        frame: &Frame,
        mut stored: Vec<Field>,
        computed: Vec<Computed>,
    ) -> Result<Relation> {
        if stored.is_empty() {
            // Something has to say where there are some.
            let Some((first, _)) = frame.fields().next() else {
                return not_built(frame, "counting entries, whether or not one is stored");
            };
            stored.push((frame.clone(), first.clone()));
        }
        let mut fields: Vec<Name> = stored.iter().map(|(_, name)| name.clone()).collect();
        in_order(frame, &mut fields);
        let read = in_strips(self.metadata, self.limits, self.result, frame, fields, None)?;
        let names = stored.into_iter().map(|field| (field.clone(), field.1));
        let relation = Relation {
            frame: read,
            names: names.collect(),
        };
        let (role, _) = nested(&relation.frame);
        self.grow(relation, computed, &[(role.clone(), role)], None)
    }

    /// The rows of each strip as lists, with those that are computed from them or from the entries.
    fn rows(
        &self,
        stored: Vec<Field>,
        computed: Vec<Computed>,
        later: &[&Field],
        entries: &Relation,
    ) -> Result<Relation> {
        let frame = match stored.first() {
            Some((frame, _)) => frame.clone(),
            None => {
                let (_, row) = self
                    .entries
                    .calls
                    .as_ref()
                    .expect("something is over the rows");
                self.metadata.listing(row)
            }
        };
        if stored.iter().any(|(other, _)| *other != frame) {
            return not_built(
                &frame,
                "two frames of rows next to entries that stay sparse",
            );
        }
        let mut fields: Vec<Name> = stored.iter().map(|(_, name)| name.clone()).collect();
        in_order(&frame, &mut fields);
        let (layout, _) = super::strips(self.metadata, self.result, &frame)?;
        let taken = fields.iter().chain(layout.top.iter().map(|(role, _)| role));
        let at = unused_name(&taken.collect::<Vec<_>>(), "at");
        let index = Some(at.clone());
        let sites = in_strips(
            self.metadata,
            self.limits,
            self.result,
            &frame,
            fields,
            index,
        )?;
        let [strip, row] = [0, 1].map(|i| sites.top()[i].clone());

        // What is computed from the stored fields alone is computed as they are read. Then the lists have only
        // what is needed later.
        let is_stored = |one: &Computed| !one.is_reduced && one.reads.values().all(is_read);
        let (first, rest): (Vec<_>, Vec<_>) = computed.into_iter().partition(is_stored);
        let is_carried = |field: &&Field| {
            let mut reads = rest.iter().flat_map(|one| one.reads.values());
            later.contains(field) || reads.any(|read| read == *field)
        };
        let along = vec![(row.role.clone(), row.role.clone())];
        let here = |field: &Field| FieldRef::new(ROWS, &field.1);
        let own = Subscript::Through(FieldRef::new(ROWS, &at));
        let mut names = HashMap::new();
        let mut outputs = vec![ScheduledOutput {
            name: at.clone(),
            nested: along.clone(),
            aggregator: None,
            body: ScheduledBody::Index(own),
        }];
        for field in stored.iter().filter(is_carried) {
            names.insert(field.clone(), field.1.clone());
            outputs.push(ScheduledOutput {
                name: field.1.clone(),
                nested: along.clone(),
                aggregator: None,
                body: copy(field, here(field)),
            });
        }
        for one in &first {
            let taken = outputs.iter().map(|output| &output.name);
            let taken = taken.chain([&strip.role, &row.role]).collect::<Vec<_>>();
            let name = unused_name(&taken, &one.of.1);
            names.insert(one.of.clone(), name.clone());
            outputs.push(one.line(name, along.clone(), &here));
        }
        let vars = [&strip, &row].map(|top| (top.role.clone(), top.dimension.clone()));
        let frame = Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vars.to_vec(),
            inputs: vec![input(ROWS, &sites, vec![])],
            top: vec![(strip.role.clone(), Target::Var(strip.role))],
            outputs,
        })?;
        self.grow(
            Relation { frame, names },
            rest,
            &along,
            Some((entries, &at)),
        )
    }

    /// The columns, with those that are computed from them or from the entries.
    fn cols(
        &self,
        stored: Vec<Field>,
        computed: Vec<Computed>,
        result: &[Field],
        entries: [Option<&Relation>; 2],
        rows: Option<&Relation>,
    ) -> Result<Relation> {
        let frame = match stored.first() {
            Some((frame, _)) => frame.clone(),
            None => self.metadata.listing(&self.entries.col),
        };
        if stored.iter().any(|(other, _)| *other != frame) {
            return not_built(
                &frame,
                "two frames of columns next to entries that stay sparse",
            );
        }
        let mut fields: Vec<Name> = stored.iter().map(|(_, name)| name.clone()).collect();
        in_order(&frame, &mut fields);
        let (role, _) = frame.only_role()?;
        let read = Scheduled::read(
            &[role],
            vec![ReadPart {
                frame: frame.clone(),
                fields,
                nested: Vec::<(Name, Places)>::new(),
            }],
        )?;
        let names = stored.into_iter().map(|field| (field.clone(), field.1));
        let read = Relation {
            frame: read,
            names: names.collect(),
        };
        let (reductions, maps): (Vec<_>, Vec<_>) =
            computed.into_iter().partition(|one| one.is_reduced);
        if reductions.is_empty() {
            return self.grow(read, maps, &[], None);
        }

        let is_of_blocks = |one: &&Computed| self.is_of_blocks(one);
        let (of_blocks, of_calls): (Vec<_>, Vec<_>) = reductions.iter().partition(is_of_blocks);
        let mut reduced: Vec<(&str, Relation)> = Vec::new();
        for (i, own) in [of_calls, of_blocks].into_iter().enumerate() {
            if !own.is_empty() {
                let entries = entries[i].expect("the lines go over them");
                let rows = rows.filter(|_| i == 0);
                reduced.push((REDUCED[i], self.reduced(&own, entries, rows)?));
            }
        }
        let was_reduced = |field: &Field| {
            let mut reduced = reduced.iter();
            reduced.find_map(|(name, of)| Some(FieldRef::new(name, of.names.get(field)?)))
        };

        // What was reduced is joined to the columns once, by the statement that reads it first. It takes what
        // is read after it too.
        let is_first = |one: &Computed| {
            let mut reads = one.reads.values();
            reads.all(|field| was_reduced(field).is_some() || read.names.contains_key(field))
        };
        let (first, maps): (Vec<_>, Vec<_>) = maps.into_iter().partition(is_first);
        let var = read.frame.top()[0].clone();
        let mut outputs: Vec<ScheduledOutput<Expr>> = Vec::new();
        let mut names = read.names.clone();
        let next = |outputs: &[ScheduledOutput<Expr>], name: &Name| {
            let own = read.frame.fields().iter().map(|field| &field.name);
            let new = outputs.iter().map(|output| &output.name);
            unused_name(&own.chain(new).chain([&var.role]).collect::<Vec<_>>(), name)
        };
        let is_later = |field: &Field| {
            result.contains(field)
                || maps
                    .iter()
                    .any(|one| one.reads.values().any(|read| read == field))
        };
        for one in reductions.iter().filter(|one| is_later(&one.of)) {
            let name = next(&outputs, &one.of.1);
            outputs.push(ScheduledOutput {
                name: name.clone(),
                nested: vec![],
                aggregator: None,
                body: copy(&one.of, was_reduced(&one.of).expect("it was")),
            });
            names.insert(one.of.clone(), name);
        }
        for one in &first {
            let name = next(&outputs, &one.of.1);
            let at = |field: &Field| match read.names.get(field) {
                Some(name) => FieldRef::new(ROWS, name),
                None => was_reduced(field).expect("it was, or it is stored"),
            };
            outputs.push(one.line(name.clone(), vec![], &at));
            names.insert(one.of.clone(), name);
        }
        let here = ScheduledSubscript::Var(var.role.clone());
        let mut inputs = vec![input(ROWS, &read.frame, vec![])];
        inputs.extend(reduced.iter().map(|(name, of)| ScheduledInput {
            name: (*name).into(),
            frame: of.frame.clone(),
            at: [(of.frame.top()[0].role.clone(), here.clone())].into(),
        }));
        let frame = Scheduled::statement(ScheduledStatement {
            extends: Some(ROWS.into()),
            vars: vec![(var.role.clone(), var.dimension)],
            inputs,
            top: vec![(var.role.clone(), Target::Var(var.role))],
            outputs,
        })?;
        self.grow(Relation { frame, names }, maps, &[], None)
    }

    /// What some lines reduce the entries to, for each column.
    fn reduced(
        &self,
        lines: &[&Computed],
        entries: &Relation,
        rows: Option<&Relation>,
    ) -> Result<Relation> {
        let mut known: Vec<Name> = vec![];
        let mut names = HashMap::new();
        let col = entries.frame.top()[1].clone();
        let mut pass = self.pass(entries, rows)?;
        let (along, _) = pass.vars[1].clone();
        for one in lines {
            let taken: Vec<&Name> = known.iter().chain([&col.role]).collect();
            let name = unused_name(&taken, &one.of.1);
            let at = |field: &Field| match entries.names.get(field) {
                Some(name) => FieldRef::new(ENTRIES, name),
                None => FieldRef::new(ROWS, &rows.expect("they are needed").names[field]),
            };
            let mut line = one.line(name.clone(), vec![], &at);
            if let ScheduledBody::Term(term) = &mut line.body {
                term.measure = term.measure.as_ref().map(|measure| measure.of(&along));
            }
            pass.outputs.push(line);
            names.insert(one.of.clone(), name.clone());
            known.push(name);
        }
        pass.top = vec![(col.role.clone(), Target::Var(col.role))];
        Ok(Relation {
            frame: Scheduled::statement(pass)?,
            names,
        })
    }

    /// A relation with what is computed from it, and what is reduced to it from the entries. All that can be
    /// computed in one loop is one statement.
    fn grow(
        &self,
        mut relation: Relation,
        mut pending: Vec<Computed>,
        along: &[(Name, Name)],
        entries: Option<(&Relation, &Name)>,
    ) -> Result<Relation> {
        while !pending.is_empty() {
            let of_entries = entries.map(|(entries, _)| &entries.names);
            let is_ready = |one: &Computed| {
                one.reads.values().all(|field| {
                    let is_known = |names: &HashMap<Field, Name>| names.contains_key(field);
                    is_known(&relation.names) || of_entries.is_some_and(is_known)
                })
            };
            let is_map = |one: &Computed| !one.is_reduced && one.is_ready(&relation.names);
            let has_map = pending.iter().any(is_map);
            let is_now = |one: &Computed| if has_map { is_map(one) } else { is_ready(one) };
            let (now, later): (Vec<_>, Vec<_>) = pending.into_iter().partition(is_now);
            assert!(!now.is_empty(), "nothing is computed from itself");
            let mut statement = match entries {
                Some((entries, _)) if !has_map => self.pass(entries, Some(&relation))?,
                _ => {
                    let frame = &relation.frame;
                    let top = frame.top().iter();
                    let vars = top.map(|top| (top.role.clone(), top.dimension.clone()));
                    let inner = along
                        .iter()
                        .map(|(role, _)| (role.clone(), nested(frame).1));
                    ScheduledStatement {
                        extends: None,
                        vars: vars.chain(inner).collect(),
                        inputs: vec![input(ROWS, frame, along.to_vec())],
                        top: vec![],
                        outputs: vec![],
                    }
                }
            };
            for one in &now {
                let new = statement.outputs.iter().map(|output| &output.name);
                let own = relation.frame.fields().iter().map(|field| &field.name);
                let vars = statement.vars.iter().map(|(var, _)| var);
                let taken: Vec<&Name> = new.chain(own).chain(vars).collect();
                let name = unused_name(&taken, &one.of.1);
                let at = |field: &Field| match relation.names.get(field) {
                    Some(name) => FieldRef::new(ROWS, name),
                    None => FieldRef::new(ENTRIES, &of_entries.expect("it is ready")[field]),
                };
                let output = one.line(name, along.to_vec(), &at);
                statement.outputs.push(output);
            }
            let top = relation.frame.top().iter().map(|top| &top.role);
            statement.top = top
                .map(|role| (role.clone(), Target::Var(role.clone())))
                .collect();
            statement.extends = Some(ROWS.into());
            for (one, output) in now.iter().zip(&statement.outputs) {
                relation.names.insert(one.of.clone(), output.name.clone());
            }
            relation.frame = Scheduled::statement(statement)?;
            pending = later;
        }
        Ok(relation)
    }

    /// A loop over the entries, next to the rows of their strip if some are needed. It has no lines yet.
    fn pass(
        &self,
        entries: &Relation,
        rows: Option<&Relation>,
    ) -> Result<ScheduledStatement<Expr>> {
        let [strip, col] = [0, 1].map(|i| entries.frame.top()[i].clone());
        let (along, stored) = nested(&entries.frame);
        let var = |name: &Name| ScheduledSubscript::Var(name.clone());
        let mut inputs = Vec::new();
        let (row, at) = match rows {
            None => ((along.clone(), stored), var(&along)),
            Some(rows) => {
                let index = rows.frame.fields().iter();
                let mut index = index.filter(|field| field.value_type().is_none());
                let index = &index.next().expect("the rows have one").name;
                let (role, over) = nested(&rows.frame);
                inputs.push(input(ROWS, &rows.frame, vec![(role.clone(), role.clone())]));
                let through = ScheduledSubscript::Through(FieldRef::new(ROWS, index));
                ((role, over), through)
            }
        };
        // Both call the strip the same, as their dataset does.
        let top = [&strip, &col].map(|top| (top.role.clone(), var(&top.role)));
        inputs.push(ScheduledInput {
            name: ENTRIES.into(),
            frame: entries.frame.clone(),
            at: top.into_iter().chain([(along, at)]).collect(),
        });
        let vars = [strip, col].map(|top| (top.role, top.dimension));
        let [strip, col] = vars;
        Ok(ScheduledStatement {
            extends: None,
            vars: vec![strip, row, col],
            inputs,
            top: vec![],
            outputs: vec![],
        })
    }

    /// The rows of the strips, one by one, with these fields.
    fn open(&self, rows: &Relation, fields: &[Field]) -> Result<Scheduled> {
        let frame = &rows.frame;
        let (role, over) = nested(frame);
        let strip = &frame.top()[0];
        let mut index = frame
            .fields()
            .iter()
            .filter(|field| field.value_type().is_none());
        let index = &index.next().expect("the rows have one").name;
        let names = self.result.fields().map(|(name, _)| name);
        let outputs = names.zip(fields).map(|(name, field)| ScheduledOutput {
            name: name.clone(),
            nested: vec![],
            aggregator: None,
            body: copy(field, FieldRef::new(ROWS, &rows.names[field])),
        });
        let (own, _) = self.result.only_role()?;
        let through = Target::Through(FieldRef::new(ROWS, index));
        Ok(Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vec![
                (strip.role.clone(), strip.dimension.clone()),
                (role.clone(), over),
            ],
            inputs: vec![input(ROWS, frame, vec![(role.clone(), role)])],
            top: vec![(own.clone(), through)],
            outputs: outputs.collect(),
        })?)
    }

    /// The rows with these fields and no others, called as they are in the result.
    fn only(&self, cols: Relation, fields: &[Field]) -> Result<Scheduled> {
        let names: Vec<&Name> = self.result.fields().map(|(name, _)| name).collect();
        let known = cols.frame.fields().iter().map(|field| &field.name);
        let own = fields.iter().map(|field| &cols.names[field]);
        // Each field is over all that the result is, also one that is a copy of a field of the rows.
        let var = &cols.frame.top()[0];
        let others = self.result.roles().iter();
        let others = others.filter(|(_, over)| **over != var.dimension);
        let along: Vec<(Name, Name)> = others
            .map(|(role, _)| (role.clone(), role.clone()))
            .collect();
        let mut nested = cols.frame.fields().iter();
        let is_whole = nested.all(|field| field.nested.len() == along.len());
        if is_whole && known.eq(names.iter().copied()) && own.eq(names.iter().copied()) {
            return Ok(cols.frame);
        }
        let outputs = names.into_iter().zip(fields);
        let outputs = outputs.map(|(name, field)| ScheduledOutput {
            name: name.clone(),
            nested: along.clone(),
            aggregator: None,
            body: copy(field, FieldRef::new(ROWS, &cols.names[field])),
        });
        let vars = along
            .iter()
            .map(|(role, _)| (role.clone(), self.result.roles()[role].clone()));
        let vars = [(var.role.clone(), var.dimension.clone())]
            .into_iter()
            .chain(vars);
        Ok(Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vars.collect(),
            inputs: vec![input(ROWS, &cols.frame, along.clone())],
            top: vec![(var.role.clone(), Target::Var(var.role.clone()))],
            outputs: outputs.collect(),
        })?)
    }
}

/// The dimension that the lists of a frame are over, and its role.
fn nested(frame: &Scheduled) -> (Name, Dimension) {
    let mut lists = frame.fields().iter().flat_map(|field| &field.nested);
    lists.next().expect("it has lists").clone()
}

/// An input that is read at variables called as its top-level roles are, and its lists at these.
fn input(name: &str, frame: &Scheduled, lists: Vec<(Name, Name)>) -> ScheduledInput {
    let top = frame
        .top()
        .iter()
        .map(|top| (top.role.clone(), top.role.clone()));
    let at = top.chain(lists);
    ScheduledInput {
        name: name.into(),
        frame: frame.clone(),
        at: at
            .map(|(role, var)| (role, ScheduledSubscript::Var(var)))
            .collect(),
    }
}
