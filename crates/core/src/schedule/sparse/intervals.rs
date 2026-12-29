//! What is reduced from the reference data to each interval of a small table, for each column.
//!
//! ```text
//! L [][x] = X.{start, end}                                          the table, as lists
//! G [] = { x_of[][sparse p : run] = lookup(genome[p] in L, contains) }   one list of runs
//! F [strip, x] = { y[strip, G.x_of[p]][c] <- … weight bp(p) }       a pass over the blocks
//! F1 [x] = { y[x][c] <- sum(F.y[strip, x][c]) }                     intervals that cross a strip
//! X1 = X + { y[x][c] = F1.y[x][c] else fill }
//! ```
//!
//! The blocks are in the order of their sample within a strip, so an interval is complete only at the end of the
//! strip. Reducing within each strip first holds the intervals of one strip, and not those of a task.
//!
//! Not built yet: aggregators whose results cannot be added up, which would pass on their states; a table that is
//! not small; what is reduced further; and lines that read the columns.

use std::collections::HashMap;

use super::{Computed, ENTRIES, Entries, Over, Relation, Sparse, input, nested};
use crate::expr::{Expr, FieldRef};
use crate::frames::{
    Dimension, Frame, FrameKind, Match, Measure, ReadPart, Scheduled, ScheduledBody,
    ScheduledInput, ScheduledOutput, ScheduledStatement, Subscript, Target, Term,
};
use crate::schedule::{Field, ROWS, Result, copy, in_order, is_points, line, not_built};
use crate::types::{Name, unused_name};

/// What a statement calls the interval of each point.
const INTERVALS: &str = "G";
/// What a statement calls what was reduced to each interval.
const REDUCED: &str = "R";

/// The intervals that the points of the genome are looked up in.
#[derive(Clone)]
pub(super) struct Intervals {
    /// The Lookup, and its index field.
    lookup: Frame,
    index: Name,
    /// The table, and its dimension.
    pub(super) table: Frame,
    pub(super) over: Dimension,
}

impl Intervals {
    /// Those of a Lookup, if it is of the points of a genome.
    pub(super) fn of(frame: &Frame) -> Option<Intervals> {
        let FrameKind::Lookup {
            of,
            into,
            index,
            matches: Match::Contains,
            ..
        } = frame.kind()
        else {
            return None;
        };
        let (_, over) = into.only_role().ok()?;
        is_points(of).then(|| Intervals {
            lookup: frame.clone(),
            index: index.clone(),
            table: into.clone(),
            over: over.clone(),
        })
    }

    /// Whether a subscript is the interval that a point is in.
    pub(super) fn is_at(&self, statement: &crate::frames::Statement, at: &Subscript) -> bool {
        let Subscript::Through(field) = at else {
            return false;
        };
        let mut inputs = statement.branches[0].inputs.iter();
        let input = inputs.find(|input| input.name == field.input);
        input.is_some_and(|input| input.frame == self.lookup) && field.field == self.index
    }
}

impl Sparse<'_> {
    /// What is reduced to each interval and column, next to the fields of the table.
    pub(super) fn groups(
        &self,
        stored: Vec<Field>,
        computed: Vec<Computed>,
        blocks: &Relation,
    ) -> Result<Relation> {
        let Entries { intervals, col, .. } = self.entries;
        let intervals = intervals.as_ref().expect("something is over them");
        let table = &intervals.table;
        if stored.iter().any(|(other, _)| other != table) {
            return not_built(table, "two frames over the intervals of the reference data");
        }
        let (role, over) = table.only_role()?;
        let own = |one: &Computed| self.over(&one.of.0) == Ok(Over::Intervals);
        let (on_rows, others): (Vec<_>, Vec<_>) = computed.into_iter().partition(own);
        let (reductions, maps): (Vec<_>, Vec<_>) =
            others.into_iter().partition(|one| one.is_reduced);

        let of_strips = self.in_each_strip(&reductions, intervals, blocks)?;
        let whole = self.over_strips(&reductions, &of_strips)?;

        let mut fields: Vec<Name> = stored.iter().map(|(_, name)| name.clone()).collect();
        in_order(table, &mut fields);
        let read = ReadPart {
            frame: table.clone(),
            fields,
            nested: vec![],
        };
        let read = Relation {
            frame: Scheduled::read(&[role], vec![read])?,
            names: stored
                .into_iter()
                .map(|field| (field.clone(), field.1))
                .collect(),
        };
        let read = self.grow(read, on_rows, &[], None)?;

        // What was reduced is joined to the table once, by the statement that reads it first. It takes what is read
        // after it too.
        let known = |field: &Field| {
            let reduced = || Some(FieldRef::new(REDUCED, whole.names.get(field)?));
            match read.names.get(field) {
                Some(name) => Some(FieldRef::new(ROWS, name)),
                None => reduced(),
            }
        };
        let is_first = |one: &Computed| one.reads.values().all(|field| known(field).is_some());
        let (first, maps): (Vec<_>, Vec<_>) = maps.into_iter().partition(is_first);
        let result = self.wanted();
        let is_later = |field: &Field| {
            let mut later = maps.iter().flat_map(|one| one.reads.values());
            result.contains(field) || later.any(|read| read == field)
        };
        let along = vec![(col.label().clone(), col.label().clone())];
        let mut names = read.names.clone();
        let mut outputs: Vec<ScheduledOutput<Expr>> = Vec::new();
        let next = |outputs: &[ScheduledOutput<Expr>], name: &Name| {
            let own = read.frame.fields().iter().map(|field| &field.name);
            let new = outputs.iter().map(|output| &output.name);
            let taken = own.chain(new).chain([role, col.label()]);
            unused_name(&taken.collect::<Vec<_>>(), name)
        };
        for one in reductions.iter().filter(|one| is_later(&one.of)) {
            let name = next(&outputs, &one.of.1);
            outputs.push(ScheduledOutput {
                name: name.clone(),
                nested: along.clone(),
                aggregator: None,
                body: copy(&one.of, known(&one.of).expect("it was reduced")),
            });
            names.insert(one.of.clone(), name);
        }
        for one in &first {
            let name = next(&outputs, &one.of.1);
            let at = |field: &Field| known(field).expect("it was looked at");
            outputs.push(one.line(name.clone(), along.clone(), &at));
            names.insert(one.of.clone(), name);
        }
        let frame = Scheduled::statement(ScheduledStatement {
            extends: Some(ROWS.into()),
            vars: vec![
                (role.clone(), over.clone()),
                (col.label().clone(), col.clone()),
            ],
            inputs: vec![
                input(ROWS, &read.frame, vec![]),
                input(REDUCED, &whole.frame, along.clone()),
            ],
            top: vec![(role.clone(), Target::Var(role.clone()))],
            outputs,
        })?;
        self.grow(Relation { frame, names }, maps, &along, None)
    }

    /// `G`: the runs of the genome that an interval contains.
    fn runs(&self, intervals: &Intervals, genome: &Dimension) -> Result<Scheduled> {
        let table = &intervals.table;
        let key: Vec<Name> = table
            .unique_key()?
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let bytes: u64 = key
            .iter()
            .map(|name| self.metadata.bytes(table, name))
            .sum();
        if bytes > self.limits.max_small {
            return not_built(table, "what contains a point, in a table that is not small");
        }
        let (role, over) = table.only_role()?;
        let read = ReadPart {
            frame: table.clone(),
            fields: key.clone(),
            nested: vec![],
        };
        let read = Scheduled::read(&[role], vec![read])?;
        let lists = key.iter().map(|name| ScheduledOutput {
            name: name.clone(),
            nested: vec![(role.clone(), role.clone())],
            aggregator: None,
            body: ScheduledBody::Term(Term::value(Expr::Field(FieldRef::new(ROWS, name)))),
        });
        let lists = Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vec![(role.clone(), over.clone())],
            inputs: vec![input(ROWS, &read, vec![])],
            top: vec![],
            outputs: lists.collect(),
        })?;
        let lists = lists.materialize();

        let points = Scheduled::points(genome)?;
        let point = points.top()[0].role.clone();
        let lookup = crate::frames::Lookup {
            at: vec![FieldRef::new(ROWS, &points.fields()[0].name)],
            key: key
                .iter()
                .map(|name| FieldRef::new(INTERVALS, name))
                .collect(),
        };
        let runs = Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vec![(point.clone(), genome.clone())],
            inputs: vec![
                input(ROWS, &points, vec![]),
                ScheduledInput {
                    name: INTERVALS.into(),
                    frame: lists,
                    at: [].into(),
                },
            ],
            top: vec![],
            outputs: vec![ScheduledOutput {
                name: intervals.index.clone(),
                nested: vec![(point.clone(), point)],
                aggregator: None,
                body: ScheduledBody::Interval(lookup),
            }],
        })?;
        Ok(runs.materialize())
    }

    /// `F`: what the blocks of each strip give to each interval.
    fn in_each_strip(
        &self,
        lines: &[Computed],
        intervals: &Intervals,
        blocks: &Relation,
    ) -> Result<Relation> {
        let (_, genome) = self.entries.blocks.as_ref().expect("something reads them");
        let runs = self.runs(intervals, genome)?;
        let [strip, col] = [0, 1].map(|i| blocks.frame.top()[i].clone());
        let (point, points) = nested(&blocks.frame);
        let (role, _) = intervals.table.only_role()?;
        let mut names: HashMap<Field, Name> = HashMap::new();
        let mut outputs = Vec::new();
        for one in lines {
            let taken = names.values().chain([&strip.role, &col.role, role]);
            let name = unused_name(&taken.collect::<Vec<_>>(), &one.of.1);
            let at = |field: &Field| FieldRef::new(ENTRIES, &blocks.names[field]);
            let along = vec![(col.role.clone(), col.role.clone())];
            let mut line = one.line(name.clone(), along, &at);
            if let ScheduledBody::Term(term) = &mut line.body {
                term.measure = term
                    .measure
                    .as_ref()
                    .map(|measure| Measure::of(measure, &point));
            }
            outputs.push(line);
            names.insert(one.of.clone(), name);
        }
        let (of_runs, _) = nested(&runs);
        let through = FieldRef::new(INTERVALS, &intervals.index);
        let frame = Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vec![
                (strip.role.clone(), strip.dimension),
                (col.role, col.dimension),
                (point.clone(), points),
            ],
            inputs: vec![
                input(INTERVALS, &runs, vec![(of_runs, point.clone())]),
                input(ENTRIES, &blocks.frame, vec![(point.clone(), point)]),
            ],
            top: vec![
                (strip.role.clone(), Target::Var(strip.role)),
                (role.clone(), Target::Through(through)),
            ],
            outputs,
        })?;
        Ok(Relation { frame, names })
    }

    /// `F1`: the same for whole intervals.
    fn over_strips(&self, lines: &[Computed], parts: &Relation) -> Result<Relation> {
        let [strip, over] = [0, 1].map(|i| parts.frame.top()[i].clone());
        let (col, cols) = nested(&parts.frame);
        let mut outputs = Vec::new();
        for one in lines {
            let (_, aggregator) = line(one.statement, &one.of.1);
            if !matches!(aggregator.map(|name| &**name), Some("count" | "sum")) {
                let form = "the results of this aggregator, which cannot be added up";
                return not_built(&one.of.0, form);
            }
            let name = &parts.names[&one.of];
            let part = Expr::Field(FieldRef::new(ROWS, name));
            outputs.push(ScheduledOutput {
                name: name.clone(),
                nested: vec![(col.clone(), col.clone())],
                aggregator: Some("sum".into()),
                body: ScheduledBody::Term(Term::value(part)),
            });
        }
        let frame = Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vec![
                (strip.role, strip.dimension),
                (over.role.clone(), over.dimension),
                (col.clone(), cols),
            ],
            inputs: vec![input(ROWS, &parts.frame, vec![(col.clone(), col)])],
            top: vec![(over.role.clone(), Target::Var(over.role))],
            outputs,
        })?;
        Ok(Relation {
            frame,
            names: parts.names.clone(),
        })
    }
}
