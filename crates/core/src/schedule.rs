//! The pass that turns unscheduled frames into scheduled frames.
//!
//! There are two schedules so far. `sparse` is for entries that are stored in strips and stay sparse. The other,
//! described here, is for dense entries stored as a list for each row. The rows are read
//! at full width, so what is computed from the entries of a row joins its row with no join. A frame
//! over the columns alone is small: it is materialized as lists, and is a value to its readers. So is
//! a small table that something is looked up in, and the lookup is a search in the list of its key.
//!
//! A lookup in a table that is not small is a join of rows in the order of one key, and so is one in the
//! rows of the entries. It has no statement of its own. The first statement that needs a field of a row
//! that it finds takes all that are needed from then on. The scans of both sides are cut at the same
//! keys, which are where files of the side with the entries end.
//!
//! - A pass over the rows is one relation that grows. It has every field its reader needs, at every
//!   filter on the way, and a statement over the rows adds to it.
//! - The entries are read at one set of columns, the nearest that every reader's come from. A reader
//!   of fewer columns gathers them, in the statement that uses them.
//! - A reduction over the rows ends a pass. Those that could run side by side share one.
//! - A group of the rows is a row of a new relation, by its key. All that is reduced by one Group is one
//!   statement, which lists the groups too, and a pass can go on from there.
//! - Calls and reference blocks that are stored in strips become entries strip by strip, in a statement with
//!   a line of each field for each, and then a pass goes on as from a read. A task has whole strips.
//! - A product of the columns with themselves ends a pass too. If a task can hold a whole result, the rows
//!   are multiplied as they are computed, and are read once, at two variables over the columns. If not, what
//!   is multiplied is stored as tiles, and the product of those is computed in boxes.
//! - A frame that two passes need is computed in both.
//! - A sort is of a small frame, or of a table that has no entries.
//!
//! Anything else is an error that names the frame. Not built yet: a program that has a ragged dimension; lines over
//! different variables in one statement, but for sparse calls next to the reference data; the blocked order; choosing the shape of
//! boxes and the size of tiles, which are given, and boxes of anything but a product; dense entries next to
//! sparse ones; reductions of the rows at two sets of columns in one pass; a lookup in a large table by another key than that of the rows, or from
//! the columns, or next to dense calls; groups of the columns, a lookup in groups, and reductions by one
//! Group at two sets of columns; other joins; a product of two sets of columns or of rows, one with a weight,
//! and several in one pass; and everything else on the design page.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use crate::aggregators;
use crate::expr::{Expr, FieldRef, TypedExpr, TypedKind};
use crate::frames::{
    Action, Body, Cell, Cuts, Dimension, DimensionKind, FieldType, Frame, FrameError, FrameKind,
    Key, Line, Lookup, Loop, Match, NO_BLOCKS, NO_RAGGED, Output, Place, Places, ReadPart,
    ReadStrips, Scheduled, ScheduledAction, ScheduledBody, ScheduledInput, ScheduledOutput,
    ScheduledStatement, ScheduledSubscript, Statement, StoredFrame, Subscript, THIS, Target, Term,
    Tiles,
};
use crate::layout::{Coord, Layout};
use crate::types::{Name, Value, key_order, unused_name};

mod sparse;

/// What is known of the stored datasets.
pub trait Metadata {
    /// The number of coordinates of a stored dimension.
    fn coordinates(&self, dimension: &Dimension) -> usize;
    /// Whether the entries over a stored dimension are lists along it, with a list on each row.
    fn is_in_lists(&self, dimension: &Dimension) -> bool;
    /// The stored frame that has a row for each coordinate of a stored dimension.
    fn listing(&self, dimension: &Dimension) -> Frame;
    /// The bytes that a field of a stored frame takes in memory.
    fn bytes(&self, frame: &Frame, field: &Name) -> u64;
    /// The keys of the first and the last row of each file of a stored dimension, in order. A file with
    /// no rows is left out.
    fn files(&self, dimension: &Dimension) -> Vec<[Vec<Value>; 2]>;
    /// The layout of a frame that is stored in strips of the genome, and how many there are. The strip is
    /// its first variable, and the columns are the next if it is over them.
    fn strips(&self, frame: &Frame) -> Option<(Layout, usize)>;
}

/// What [`ScheduledAction::parse`] has to know of a stored frame.
pub fn stored_frame(metadata: &dyn Metadata, frame: &Frame) -> StoredFrame {
    let listed = frame.roles().iter();
    let listed = listed.filter(|(_, dimension)| dimension.domain().is_none());
    let counts = listed.map(|(role, over)| (role.clone(), metadata.coordinates(over)));
    StoredFrame {
        frame: frame.clone(),
        counts: counts.collect(),
        strips: metadata.strips(frame).map(|(layout, _)| layout),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most bytes of a table that every task may hold a copy of.
    pub max_small: u64,
    /// The most ranges of keys that the two sides of a join are cut into.
    pub partitions: usize,
    /// The most bytes of a result that a task may hold. A larger product is computed in boxes.
    pub max_held: u64,
    /// The rows and columns of a tile.
    pub tile: [usize; 2],
    /// The blocks in a box of a product: along its first set of columns, along the other, and strips.
    pub product_box: [usize; 3],
    /// The processes that run tasks.
    pub workers: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_small: 64 << 20,
            partitions: 16,
            max_held: 4 << 30,
            tile: [256, 4096],
            product_box: [4, 4, 64],
            workers: 1,
        }
    }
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

pub fn schedule(
    action: &Action,
    metadata: &dyn Metadata,
    limits: Limits,
) -> Result<ScheduledAction> {
    if let Some(ragged) = action.ragged() {
        return not_built(ragged, "running a program that has a ragged dimension");
    }
    if let Some(entries) = sparse::entries(action, metadata) {
        let frame = sparse::schedule(action, &entries, metadata, limits)?;
        return Ok(ScheduledAction::Collect(frame));
    }
    Ok(ScheduledAction::Collect(
        Scheduler::new(action, metadata, limits)?.result(action)?,
    ))
}

/// A field of an unscheduled frame.
type Field = (Frame, Name);

/// A field that a statement reads, where filters, sorts and frames that only copy it are taken out.
struct Read {
    of: Field,
    at: At,
}

/// Where a field is read.
enum At {
    /// At the variables of the statement: it has one over rows and one over columns.
    Here,
    /// Where a Lookup found it: at what this index field into the dimension holds.
    Found(Dimension, Box<Read>),
}

impl Read {
    fn here(of: Field) -> Read {
        Read { of, at: At::Here }
    }
}

/// A field that the rows of a pass hold.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Held {
    of: Field,
    /// If the field is not over the rows: the Lookups that lead to it from them, each of which is a
    /// join.
    by: Vec<Frame>,
}

impl From<Field> for Held {
    fn from(of: Field) -> Held {
        Held { of, by: vec![] }
    }
}

/// A scheduled frame, and the column that holds each unscheduled field in it. A field over a
/// dimension that was then filtered is in the same column.
#[derive(Clone)]
struct Columns {
    frame: Scheduled,
    names: HashMap<Held, Name>,
    /// The sets of columns that the lists of a pass over the rows are over, and the role of each.
    sets: Vec<(Dimension, Name)>,
}

impl Columns {
    fn name(&self, field: &Field) -> &Name {
        &self.names[&Held::from(field.clone())]
    }
}

/// A field that a pass over the rows has to have.
#[derive(Clone, PartialEq, Eq)]
struct Want {
    held: Held,
    /// The columns it is needed at, if it varies along them.
    cols: Option<Dimension>,
}

impl Want {
    fn on_rows(of: Field) -> Want {
        Want {
            held: of.into(),
            cols: None,
        }
    }
}

/// What a pass does with the rows of one filter: the outputs of a frame that it computes, or the fields
/// that it takes from where a Lookup points.
enum Step {
    Compute(Vec<Name>),
    Join(Vec<Want>),
}

/// What the rows of a statement's result are.
#[derive(Clone, Copy)]
enum Gives<'f> {
    /// Those of the relation it is over, whose fields it has too.
    TheRows,
    /// The groups of this Group, whose fields it has too.
    Groups(&'f Frame),
    /// There is one, for all rows.
    One,
}

/// A statement over the rows, the columns, or both. A Lookup is one with no lines of its own.
struct Form<'a> {
    lines: Option<&'a Statement>,
    /// What every one of those is over.
    over: Option<&'a Loop>,
    /// Whether it reduces the rows by a Group.
    by_group: bool,
    row: Option<(Name, Dimension)>,
    col: Option<(Name, Dimension)>,
    /// A second variable over the columns, if the frame is over both.
    other: Option<(Name, Dimension)>,
}

impl Form<'_> {
    fn keeps(&self, var: Option<&(Name, Dimension)>) -> bool {
        let is_reduced = |var| self.over.is_some_and(|over| over.is_reduced(var));
        var.is_some_and(|(var, _)| !is_reduced(var))
    }

    /// Whether it reduces the rows, and so ends a pass over them.
    fn ends(&self) -> bool {
        self.row.is_some() && !self.keeps(self.row.as_ref())
    }
}

/// The only line of an output, and its aggregator.
fn line<'a>(statement: &'a Statement, output: &Name) -> (&'a Line, Option<&'a Name>) {
    line_of(statement, 0, output)
}

fn line_of<'a>(statement: &'a Statement, i: usize, output: &Name) -> (&'a Line, Option<&'a Name>) {
    let output = statement.output(output).expect("the frame has the field");
    (&output.lines[i], output.aggregator.as_ref())
}

/// Whether several lines write a field. The only such statement that is built makes dense calls, of what is
/// stored in strips.
fn has_parts(statement: &Statement) -> bool {
    let mut outputs = statement.outputs.iter();
    outputs.any(|output| output.lines.len() > 1)
}

/// What every line of a statement is over, whatever each reads there.
fn only_loop(statement: &Statement) -> Option<&Loop> {
    let mut loops = statement.loops();
    let first = loops.next()?;
    let is_same = |over: &Loop| {
        let has = |(var, of): &(Name, Dimension)| {
            let known = first.vars.iter().find(|(name, _)| name == var);
            known.is_some_and(|(_, known)| known == of)
                && first.is_reduced(var) == over.is_reduced(var)
        };
        over.to == first.to && over.vars.len() == first.vars.len() && over.vars.iter().all(has)
    };
    loops.all(is_same).then_some(first)
}

/// Whether these are the points of a continuous dimension.
fn is_points(frame: &Frame) -> bool {
    matches!(frame.kind(), FrameKind::Points)
}

/// Whether a field is one that its frame computes, and not one that a constructor made or carries.
fn is_computed(frame: &Frame) -> bool {
    matches!(frame.kind(), FrameKind::Index(_) | FrameKind::Lookup { .. })
}

/// What a part of dense calls reads: a frame that is stored in strips, at the rows, or at the loci they have. Then it is
/// also the field that has those, and the genome.
#[derive(Clone, PartialEq, Eq)]
struct Branched {
    frame: Frame,
    locus: Option<(Field, Dimension)>,
}

struct Scheduler<'a> {
    metadata: &'a dyn Metadata,
    limits: Limits,
    frames: Vec<&'a Frame>,
    /// The filter, the sort or the Group that made each dimension that is not stored.
    made: HashMap<Dimension, &'a Frame>,
    /// The stored dimensions that are held as lists: the columns, and small tables that something is
    /// looked up in.
    cols: Vec<Dimension>,
    /// The stored dimensions where a lookup is a join.
    joined: Vec<Dimension>,
    /// For each Lookup that asks what another did, at the same rows or some of them, that one.
    asked_before: HashMap<Frame, &'a Frame>,
    /// Where a pass that joins cuts its scans of a stored dimension, or one that groups by its key.
    cuts: HashMap<Dimension, Cuts>,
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
    fn new(
        action: &'a Action,
        metadata: &'a dyn Metadata,
        limits: Limits,
    ) -> Result<Scheduler<'a>> {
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
        let mut looked_up: Vec<(&Frame, Dimension)> = Vec::new();
        let mut with_entries: Vec<Dimension> = Vec::new();
        let mut scheduler = Scheduler {
            metadata,
            limits,
            made: HashMap::new(),
            cols: vec![],
            joined: vec![],
            asked_before: HashMap::new(),
            cuts: HashMap::new(),
            carried: HashMap::new(),
            together: vec![],
            values: RefCell::default(),
            lists: RefCell::default(),
            frames,
        };
        // The columns of what is stored in strips become lists.
        let mut in_strips: Vec<Dimension> = Vec::new();
        for frame in &scheduler.frames {
            if let FrameKind::Read { .. } = frame.kind()
                && frame.roles().len() > 1
                && let Some((layout, _)) = metadata.strips(frame)
            {
                in_strips.push(frame.roles()[&layout.top[1].0].clone());
            }
        }
        let is_in_lists = |dimension: &Dimension| {
            in_strips.contains(dimension) || metadata.is_in_lists(dimension)
        };
        for &frame in &scheduler.frames {
            match frame.kind() {
                FrameKind::Read { .. } => {
                    let listed = frame.roles().values();
                    for dimension in listed.filter(|dimension| dimension.domain().is_none()) {
                        if !stored.contains(dimension) {
                            stored.push(dimension.clone());
                        }
                        if frame.roles().len() > 1 && !is_in_lists(dimension) {
                            with_entries.push(dimension.clone());
                        }
                    }
                }
                FrameKind::Filter { .. } | FrameKind::Sort { .. } | FrameKind::Group { .. } => {
                    let (_, dimension) = frame.only_role()?;
                    scheduler.made.insert(dimension.clone(), frame);
                }
                // It says which group a row is in, and nothing is looked up.
                FrameKind::Lookup {
                    matches: Match::Group,
                    ..
                } => {}
                // It is an index field to the locus itself.
                FrameKind::Lookup { into, .. } if is_points(into) => {}
                FrameKind::Lookup { into, .. } => {
                    let into = scheduler.stored(into.only_role()?.1);
                    if scheduler.made.contains_key(&into) {
                        return not_built(frame, "a lookup in groups");
                    }
                    looked_up.push((frame, into));
                }
                FrameKind::Index(_) | FrameKind::Points => {}
                FrameKind::Elements { .. } => unreachable!("{NO_RAGGED}"),
                FrameKind::Blocks { .. } | FrameKind::BlockOf { .. } => {
                    unreachable!("{NO_BLOCKS}")
                }
            }
        }
        for (i, (lookup, _)) in looked_up.iter().enumerate() {
            let mut before = looked_up[..i].iter().map(|(before, _)| *before);
            if let Some(same) = before.find(|before| scheduler.asks_the_same(lookup, before)) {
                scheduler.asked_before.insert((*lookup).clone(), same);
            }
        }
        let is_table = |dimension: &Dimension| {
            let mut found = looked_up.iter().map(|(_, into)| into);
            !with_entries.contains(dimension) && found.any(|into| into == dimension)
        };
        stored.retain(|dimension| !is_table(dimension));
        // Columns alone are the rows of a table.
        if stored.len() > 1 {
            stored.retain(&is_in_lists);
        } else {
            stored.clear();
        }
        // Which tables are small follows from what is read of them, and that from which are lists. So
        // take all that can be for small first.
        loop {
            scheduler.cols.clone_from(&stored);
            for (_, into) in &looked_up {
                if with_entries.contains(into) && !scheduler.joined.contains(into) {
                    scheduler.joined.push(into.clone());
                }
                if scheduler.joined.contains(into) || scheduler.cols.contains(into) {
                    continue;
                }
                scheduler.cols.push(into.clone());
            }
            scheduler.carried.clear();
            scheduler.carry(action)?;
            let is_large = |into: &&Dimension| {
                scheduler.cols.contains(into) && scheduler.bytes(into) > limits.max_small
            };
            let found = looked_up.iter().map(|(_, into)| into);
            let Some(large) = found.into_iter().find(is_large) else {
                break;
            };
            if stored.contains(large) {
                let mut frames = looked_up.iter();
                let (frame, _) = frames.find(|(_, into)| into == large).expect("it is one");
                return not_built(frame, "a lookup in columns that are not small");
            }
            let large = large.clone();
            scheduler.joined.push(large);
        }
        let looked_up = looked_up.into_iter().map(|(frame, _)| frame);
        scheduler.cut(looked_up.collect(), &with_entries, limits.partitions);
        scheduler.share()?;
        Ok(scheduler)
    }

    /// Choose where to cut the scans of what is joined. All that is joined with each other, directly or
    /// not, is cut at the same keys: where files end that something is looked up from, with its entries
    /// if there are any.
    fn cut(&mut self, lookups: Vec<&Frame>, with_entries: &[Dimension], partitions: usize) {
        // Those that are asked from, with the number of fields of the key.
        type Asking = Vec<(Dimension, usize)>;
        let mut together: Vec<(Vec<Dimension>, Asking)> = Vec::new();
        for lookup in lookups {
            let Ok(length) = self.join_on(lookup) else {
                continue;
            };
            let (from, into) = self.ends(lookup);
            let (from, into) = (self.stored(from), self.stored(into));
            let mut one = (vec![from.clone(), into.clone()], vec![(from, length)]);
            let mut apart = Vec::new();
            for (dimensions, asking) in together {
                if dimensions.iter().any(|dimension| one.0.contains(dimension)) {
                    one.0.extend(dimensions);
                    one.1.splice(0..0, asking);
                } else {
                    apart.push((dimensions, asking));
                }
            }
            apart.push(one);
            together = apart;
        }
        for (dimensions, asking) in together {
            // The shortest key is part of the others.
            let length = asking.iter().map(|(_, length)| *length).min();
            let length = length.expect("there is a lookup");
            let is_found = |from: &Dimension| self.joined.contains(from);
            let of = asking.iter().map(|(from, _)| from);
            let of = of.max_by_key(|from| (with_entries.contains(from), !is_found(from)));
            let files = self.metadata.files(of.expect("there is a lookup"));
            let at = edges(&files, length, partitions);
            for dimension in dimensions {
                let by = stored_key(&dimension)[..length].to_vec();
                let at = at.clone();
                self.cuts.insert(dimension, Cuts { by, at });
            }
        }
        self.cut_between_groups(partitions);
    }

    /// Cut the scans of rows that are grouped by the first fields of their key where those change, so
    /// that no group is in two partitions. A key with few values would leave few partitions, and then
    /// they stay as they are.
    fn cut_between_groups(&mut self, partitions: usize) {
        for frame in &self.frames {
            let FrameKind::Group { .. } = frame.kind() else {
                continue;
            };
            let (length, rows) = self.grouped_on(frame);
            if length == 0 || self.is_cols(&rows) || self.cuts.contains_key(&rows) {
                continue;
            }
            let files = self.metadata.files(&rows);
            let at = edges(&files, length, partitions);
            if at.len() + 1 >= files.len().min(partitions) {
                let by = stored_key(&rows)[..length].to_vec();
                self.cuts.insert(rows, Cuts { by, at });
            }
        }
    }

    /// How many of the first fields of a stored key some rows are grouped by, if they are in the order
    /// of it, and the stored rows.
    fn grouped_on(&self, groups: &Frame) -> (usize, Dimension) {
        let of = groups.given().expect("a Group is of a frame");
        let (_, rows) = of.only_role().expect("a Group is of rows");
        let stored = self.stored(rows);
        if !self.is_as_stored(rows) {
            return (0, stored);
        }
        let by: Vec<Field> = self.needs(groups).into_values().collect();
        let is_by = |name: &&Name| by.iter().any(|field| is_read(field) && field.1 == **name);
        let length = stored_key(&stored).iter().take_while(is_by).count();
        (length, stored)
    }

    /// The dimensions that a Lookup is from and into.
    fn ends<'f>(&self, lookup: &'f Frame) -> (&'f Dimension, &'f Dimension) {
        let FrameKind::Lookup { into, .. } = lookup.kind() else {
            unreachable!("it is a Lookup")
        };
        let one = |frame: &'f Frame| frame.only_role().expect("a Lookup is from one to one").1;
        (one(lookup), one(into))
    }

    /// Whether a Lookup finds what an earlier one did, which was at the same rows or before a filter.
    fn asks_the_same(&self, lookup: &Frame, before: &Frame) -> bool {
        let (from, into) = self.ends(lookup);
        let (from_before, into_before) = self.ends(before);
        let asked = |lookup: &Frame| -> Vec<Field> {
            let needs = self.needs(lookup);
            let FrameKind::Lookup { at, .. } = lookup.kind() else {
                unreachable!("it is a Lookup")
            };
            at.iter().map(|name| needs[name].clone()).collect()
        };
        into == into_before
            && self.lineage(from).contains(from_before)
            && asked(lookup) == asked(before)
    }

    /// How many fields the key of a Lookup has, if it can be a join of rows in the order they are stored:
    /// they are looked up by the first fields of their own key, or by all of it.
    fn join_on(&self, lookup: &Frame) -> Result<usize> {
        let FrameKind::Lookup { at, into, .. } = lookup.kind() else {
            unreachable!("it is a Lookup")
        };
        let (from, to) = self.ends(lookup);
        if self.is_cols(from) {
            return not_built(lookup, "a lookup from the columns in what is not small");
        }
        let is_stored = |dimension: &Dimension, fields: Vec<Field>| {
            let names = fields.iter().map(|(_, name)| name);
            let stored = self.stored(dimension);
            let key = stored_key(&stored).iter().take(fields.len());
            self.is_as_stored(dimension) && fields.iter().all(is_read) && names.eq(key)
        };
        let needs = self.needs(lookup);
        let asked = at.iter().map(|name| needs[name].clone()).collect();
        let key = into.key_names().iter().map(|name| whole(into, name));
        if !is_stored(from, asked) || !is_stored(to, key.collect()) {
            let form = "a lookup in what is not small, by another key than its rows are stored by";
            return not_built(lookup, form);
        }
        Ok(at.len())
    }

    /// Whether these are stored coordinates, or some of them, in the order they are stored in.
    fn is_as_stored(&self, dimension: &Dimension) -> bool {
        let made = self.lineage(dimension);
        let mut made = made.iter().filter_map(|dimension| self.made.get(dimension));
        made.all(|frame| matches!(frame.kind(), FrameKind::Filter { .. }))
    }

    /// Whether a lookup in a dimension is a join.
    fn is_joined(&self, into: &Dimension) -> bool {
        self.joined.contains(&self.stored(into))
    }

    /// The field that a statement reads from its rows: the one it reads, or the index field that leads to
    /// it.
    fn held(&self, read: &Read) -> Held {
        match &read.at {
            At::Here => read.of.clone().into(),
            At::Found(into, by) if self.is_joined(into) => {
                let mut held = self.held(by);
                let (lookup, _) = std::mem::replace(&mut held.of, read.of.clone());
                held.by.push(lookup);
                held
            }
            At::Found(_, by) => self.held(by),
        }
    }

    /// Find the fields that are read at each set of columns.
    fn carry(&mut self, action: &Action) -> Result<()> {
        let mut found: Vec<(Dimension, Field)> = Vec::new();
        for &frame in &self.frames {
            match frame.kind() {
                FrameKind::Read { .. } | FrameKind::Points => {}
                FrameKind::Elements { .. } => unreachable!("{NO_RAGGED}"),
                FrameKind::Blocks { .. } | FrameKind::BlockOf { .. } => {
                    unreachable!("{NO_BLOCKS}")
                }
                FrameKind::Group { of, .. } => {
                    if self.is_cols(of.only_role()?.1) {
                        return not_built(frame, "groups of what is held as lists");
                    }
                }
                FrameKind::Lookup {
                    matches: Match::Group,
                    ..
                } => {}
                FrameKind::Lookup { into, .. } if is_points(into) => {}
                // What it reads is in strips, and not small.
                FrameKind::Index(statement) if has_parts(statement) => {}
                FrameKind::Filter { of, .. } | FrameKind::Sort { of, .. } => {
                    let (_, over) = of.only_role()?;
                    let over = self.is_cols(over).then(|| (THIS.into(), over.clone()));
                    for need in self.needs(frame).into_values() {
                        found.extend(self.at_cols(over.as_ref(), Read::here(need)));
                    }
                }
                FrameKind::Lookup { into, .. } => {
                    let (_, over) = into.only_role()?;
                    let key = into.key_names().iter().filter(|_| !self.is_joined(over));
                    found.extend(key.map(|name| (over.clone(), whole(into, name))));
                    let form = self.form(frame)?;
                    for need in self.needs(frame).into_values() {
                        found.extend(self.at_cols(form.col.as_ref(), Read::here(need)));
                    }
                }
                FrameKind::Index(statement) => {
                    let form = self.form(frame)?;
                    for read in self.reads(frame, statement.outputs.iter().map(|o| &o.name))? {
                        found.extend(self.at_cols(form.col.as_ref(), read));
                    }
                }
            }
        }
        let Action::Collect(result) = action;
        for (name, _) in result.fields() {
            let read = Read::here(whole(result, name));
            // A matrix is not small, so nothing is carried to its columns.
            if !self.is_square(result) {
                let col = self.role(result, true)?;
                found.extend(self.at_cols(col.as_ref(), read));
            }
        }
        for (at, field) in found {
            let is_computed = is_computed(&field.0);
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

    /// The fields of small frames that a read needs, and the columns it needs them at.
    fn at_cols(&self, col: Option<&(Name, Dimension)>, read: Read) -> Vec<(Dimension, Field)> {
        let Read { of, at } = read;
        match at {
            At::Found(into, by) => {
                let mut found = self.at_cols(col, *by);
                if !self.is_joined(&into) {
                    found.push((into, of));
                }
                found
            }
            At::Here => {
                let small = !of.0.roles().is_empty() && self.is_small(&of.0);
                let col = col.filter(|_| small);
                col.map(|(_, at)| (at.clone(), of)).into_iter().collect()
            }
        }
    }

    /// The size of what is read of the frames over a stored dimension alone.
    fn bytes(&self, stored: &Dimension) -> u64 {
        let mut fields: Vec<&Field> = Vec::new();
        for (cols, carried) in &self.carried {
            for field in carried.iter().filter(|_| self.stored(cols) == *stored) {
                if matches!(field.0.kind(), FrameKind::Read { .. }) && !fields.contains(&field) {
                    fields.push(field);
                }
            }
        }
        let sizes = fields.into_iter();
        sizes
            .map(|(frame, name)| self.metadata.bytes(frame, name))
            .sum()
    }

    /// Put reductions that have the same rows and as many passes below them in one pass. None of
    /// them can then need another's result.
    fn share(&mut self) -> Result<()> {
        type Key = (usize, Dimension, Option<Dimension>);
        let mut depths: HashMap<&Frame, usize> = HashMap::new();
        let mut groups: Vec<(Key, Vec<&'a Frame>)> = Vec::new();
        for &frame in &self.frames {
            let below = frame.inputs().into_iter().map(|input| depths[input]).max();
            let mut depth = below.unwrap_or(0);
            if let FrameKind::Index(statement) = frame.kind()
                && !has_parts(statement)
            {
                let form = self.form(frame)?;
                if form.other.is_some() {
                    // A product is alone in its pass.
                    depth += usize::from(form.ends());
                } else if form.ends() {
                    let (_, row) = form.row.expect("it reduces the rows");
                    let key = (depth, row, form.col.map(|(_, col)| col));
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

    /// Whether a frame is held as lists, or is one value.
    fn is_small(&self, frame: &Frame) -> bool {
        let mut over = frame.roles().values();
        frame.roles().len() <= 1 && over.all(|dimension| self.is_cols(dimension))
    }

    /// Whether a frame has a value for each two columns.
    fn is_square(&self, frame: &Frame) -> bool {
        let mut over = frame.roles().values();
        frame.roles().len() == 2 && over.all(|dimension| self.is_cols(dimension))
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
        let statement = match frame.kind() {
            FrameKind::Index(statement) => statement,
            FrameKind::Lookup { .. } => {
                return Ok(Form {
                    lines: None,
                    over: None,
                    by_group: false,
                    row: self.role(frame, false)?,
                    col: self.role(frame, true)?,
                    other: None,
                });
            }
            _ => unreachable!("only a computed frame has a statement"),
        };
        if has_parts(statement) {
            return not_built(frame, "a field that several lines write");
        }
        let Some(over) = only_loop(statement) else {
            return not_built(frame, "lines over different variables");
        };
        let values = || {
            let lines = statement.outputs.iter().flat_map(|output| &output.lines);
            lines.map(|line| &line.value)
        };
        for (output, body) in statement.outputs.iter().zip(values()) {
            if let (Some(name), Body::Term(term)) = (&output.aggregator, body) {
                let types: Vec<_> = term.args.iter().map(|arg| arg.ty().clone()).collect();
                let aggregator = aggregators::resolve(name, &types);
                let aggregator = aggregator.expect("the type checker found the aggregator");
                if !aggregator.properties().commutative {
                    return not_built(
                        frame,
                        "an aggregator that depends on the order of its input",
                    );
                }
            }
        }
        let is_index = |body: &Body| matches!(body, Body::Index(_));
        if values().any(is_index) {
            return not_built(frame, "computing an index field");
        }
        let (cols, rows): (Vec<_>, Vec<_>) =
            over.vars.iter().partition(|(_, over)| self.is_cols(over));
        if rows.len() > 1 || cols.len() > 2 {
            return not_built(frame, "a statement over two row or three column variables");
        }
        if let [(_, one), (_, other)] = &cols[..] {
            self.check_square(frame, statement, over, one == other)?;
        }
        let through = over.to.values();
        let through = through.filter(|at| matches!(at, Subscript::Through(_)));
        let through: Vec<_> = through.collect();
        for at in &through {
            // Every group has a row if they are the rows that were grouped, and maybe not if some of
            // them were dropped since.
            let place = Place::of(over, at).source();
            let is_all = match &place {
                Place::Through(cell, _) => match (cell.frame.kind(), cell.at.values().next()) {
                    (
                        FrameKind::Lookup {
                            matches: Match::Group,
                            ..
                        },
                        Some(Place::Var(var)),
                    ) => rows.iter().any(|(row, _)| row == var),
                    _ => false,
                },
                Place::Var(_) => false,
            };
            let is_kept = |(row, _): &&(Name, Dimension)| {
                let mut to = over.to.values();
                to.any(|at| *at == Subscript::Var(row.clone()))
            };
            if through.len() > 1 || !is_all || rows.iter().any(is_kept) {
                return not_built(
                    frame,
                    "writing through an index field, but for all rows to their groups",
                );
            }
        }
        Ok(Form {
            lines: Some(statement),
            over: Some(over),
            by_group: !through.is_empty(),
            row: rows.first().copied().cloned(),
            col: cols.first().copied().cloned(),
            other: cols.get(1).copied().cloned(),
        })
    }

    /// Whether a statement over two column variables is a product of the columns with themselves, or a map
    /// of such a one.
    fn check_square(
        &self,
        frame: &Frame,
        statement: &Statement,
        over: &Loop,
        same: bool,
    ) -> Result<()> {
        if !self.is_square(frame) {
            return not_built(
                frame,
                "a statement over two column variables that keeps one",
            );
        }
        if !same {
            return not_built(frame, "a frame over two sets of columns");
        }
        let mut to = over.to.values();
        if to.any(|at| !matches!(at, Subscript::Var(_))) {
            return not_built(frame, "writing a matrix through an index field");
        }
        let reduces = over.vars.len() > 2;
        let mut outputs = statement.outputs.iter();
        let is_built = outputs.all(
            |output| match (&output.aggregator, &output.lines[0].value) {
                (None, _) => !reduces,
                (Some(name), Body::Term(term)) => {
                    let is_plain = term.weight.is_none() && term.measure.is_none();
                    reduces && **name == *"dot" && is_plain
                }
                _ => false,
            },
        );
        if is_built {
            Ok(())
        } else {
            not_built(
                frame,
                "a reduction to two column variables that is not a plain dot",
            )
        }
    }

    /// What some outputs of a computed frame read.
    fn reads<'n>(
        &self,
        frame: &Frame,
        outputs: impl IntoIterator<Item = &'n Name>,
    ) -> Result<Vec<Read>> {
        let Some(statement) = self.form(frame)?.lines else {
            return Ok(self.needs(frame).into_values().map(Read::here).collect());
        };
        let mut reads = Vec::new();
        for output in outputs {
            let (line, _) = line(statement, output);
            for field in line.value.fields_read() {
                reads.push(self.read(frame, &line.over, &field)?);
            }
        }
        Ok(reads)
    }

    /// What a line over this loop reads.
    fn read(&self, frame: &Frame, over: &Loop, field: &FieldRef) -> Result<Read> {
        let cell = Cell::of(over, &field.input);
        let (cell, name) = cell.found(&field.field);
        let Some(read) = self.located(&cell, &name) else {
            let form = "a gather that is not a filter's, a sort's or a lookup's in a table";
            return not_built(frame, form);
        };
        // Before anything counts on having the rows that a join is of.
        for lookup in self.held(&read).by {
            self.join_on(&lookup)?;
        }
        Ok(read)
    }

    /// The field of a cell, if its place is one of the statement or one that a Lookup found.
    fn located(&self, cell: &Cell, name: &Name) -> Option<Read> {
        if cell.at.values().all(|at| at.filtered().is_some()) {
            let of = match self.asked_before.get(&cell.frame) {
                Some(before) if cell.frame.own_index() == Some(name) => {
                    let index = before.own_index().expect("a Lookup has one");
                    ((*before).clone(), index.clone())
                }
                _ => (cell.frame.clone(), name.clone()),
            };
            return Some(Read::here(of));
        }
        let mut places = cell.at.values();
        let (mut place, None) = (places.next()?, places.next()) else {
            return None;
        };
        // Filters and sorts are between the place that was found and that of a stored field.
        let (asking, index) = loop {
            let Place::Through(from, index) = place else {
                return None;
            };
            match from.frame.made_from() {
                Some((_, own)) if own == index => place = from.at.values().next()?,
                _ => break (from, index),
            }
        };
        // Reading a field of its group at each row would be a join of the groups with the rows.
        let FrameKind::Lookup {
            index: own,
            into,
            matches: Match::Equal,
            ..
        } = asking.frame.kind()
        else {
            return None;
        };
        let (_, into) = into.only_role().ok().filter(|_| own == index)?;
        let by = self.located(asking, index)?;
        // A copy of one value for all is not that value where nothing is found.
        let from = whole(&cell.frame, name);
        let is_one = from.0.roles().is_empty();
        Some(Read {
            of: if is_one {
                (cell.frame.clone(), name.clone())
            } else {
                from
            },
            at: At::Found(into.clone(), by.into()),
        })
    }

    /// What the condition of a filter reads, what a sort is by, or what a Lookup asks for.
    fn needs(&self, made: &Frame) -> BTreeMap<Name, Field> {
        let of = made.given().expect("a constructor's");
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
        let named = |name: &Name| columns.name(&needs[name]).clone();
        let index = unused(frame, "up");
        let new = match made.kind() {
            FrameKind::Filter { keep, .. } => {
                let keep = keep.rename(&|field| FieldRef::new(THIS, &named(&field.field)));
                frame.filter(&keep, &index)?
            }
            FrameKind::Sort { by, .. } => {
                let mut fields = frame.fields().iter();
                if fields.any(|field| !field.nested.is_empty()) {
                    return not_built(made, "a sort of rows that have entries");
                }
                if let [top] = frame.top()
                    && let Coord::Key(_) = top.coord
                {
                    return not_built(made, "a sort of groups");
                }
                let by: Vec<Name> = by.iter().map(named).collect();
                frame.sort(&by, &index)?
            }
            _ => unreachable!("only those two are made from one frame"),
        };
        Ok((new, index))
    }

    // The passes over the rows.

    /// The relation over some rows, with these fields and any that were needed on the way. Its scan is
    /// also `cut` if something on the way joins.
    fn relation(&self, over: &Dimension, wanted: Vec<Want>, cut: bool) -> Result<Columns> {
        let mut stored: Vec<Want> = Vec::new();
        let mut computed: Vec<(&Frame, Vec<Name>)> = Vec::new();
        let mut joins: Vec<(&Frame, Vec<Want>)> = Vec::new();
        let mut by_group: Vec<(&Frame, Vec<Name>)> = Vec::new();
        let mut dense: Vec<(&Frame, Vec<Name>)> = Vec::new();
        let mut before: Vec<Want> = Vec::new();
        let mut open = wanted;
        while let Some(want) = open.pop() {
            let (frame, name) = &want.held.of;
            let on_rows = want.held.by.first().unwrap_or(frame);
            if !self.is_over(on_rows, over) {
                before.push(want);
                continue;
            }
            if let Some((lookup, rest)) = want.held.by.split_first() {
                let found = Want {
                    held: Held {
                        of: want.held.of.clone(),
                        by: rest.to_vec(),
                    },
                    cols: None,
                };
                let fields = of_frame(&mut joins, self.of_action(lookup));
                if fields.is_empty() {
                    open.extend(self.needs(lookup).into_values().map(Want::on_rows));
                }
                if !fields.contains(&found) {
                    fields.push(found);
                }
                continue;
            }
            if !is_computed(frame) {
                if !stored.contains(&want) {
                    stored.push(want);
                }
                continue;
            }
            if let FrameKind::Index(statement) = frame.kind()
                && has_parts(statement)
            {
                let outputs = of_frame(&mut dense, self.of_action(frame));
                if !outputs.contains(name) {
                    outputs.push(name.clone());
                }
                continue;
            }
            if self.form(frame)?.by_group {
                let outputs = of_frame(&mut by_group, self.of_action(frame));
                if !outputs.contains(name) {
                    outputs.push(name.clone());
                }
                continue;
            }
            let outputs = of_frame(&mut computed, self.of_action(frame));
            if !outputs.contains(name) {
                outputs.push(name.clone());
                open.extend(self.wants(frame, [name])?);
            }
        }

        let cut = cut || !joins.is_empty();
        let mut columns = match self.made.get(over) {
            None if !dense.is_empty() => self.dense_rows(over, &stored, dense)?,
            None => self.stored_rows(over, &stored, cut)?,
            Some(made) if matches!(made.kind(), FrameKind::Group { .. }) => {
                self.groups(made, by_group)?
            }
            Some(made) => self.made_rows(made, before, cut)?,
        };
        let computed = computed.into_iter();
        let computed = computed.map(|(frame, outputs)| (frame, Step::Compute(outputs)));
        let joins = joins.into_iter();
        let joins = joins.map(|(frame, wanted)| (frame, Step::Join(wanted)));
        let mut steps: Vec<(&Frame, Step)> = computed.chain(joins).collect();
        let order = |frame: &Frame| self.frames.iter().position(|other| *other == frame);
        steps.sort_by_key(|(frame, _)| order(frame));
        for (frame, step) in steps {
            let grown = match step {
                Step::Join(wanted) => self.join(frame, wanted, &columns)?,
                Step::Compute(mut outputs) => {
                    // A copy of a field that a join took is that field.
                    outputs.retain(|name| match self.taken(frame, name, &columns) {
                        Some(column) => {
                            let copy = Held::from((frame.clone(), name.clone()));
                            columns.names.insert(copy, column);
                            false
                        }
                        None => true,
                    });
                    if outputs.is_empty() {
                        continue;
                    }
                    in_order(frame, &mut outputs);
                    self.compute(&[(frame, outputs)], Some(&columns), Gives::TheRows)?
                }
            };
            columns.frame = grown.frame;
            columns.names.extend(grown.names);
            columns.sets = grown.sets;
        }
        Ok(columns)
    }

    fn of_action(&self, frame: &Frame) -> &'a Frame {
        let mut frames = self.frames.iter();
        let known = frames.find(|other| **other == frame);
        known.expect("a frame of the action")
    }

    /// The column that has what an output copies, if a join took it.
    fn taken(&self, frame: &Frame, output: &Name, rows: &Columns) -> Option<Name> {
        let form = self.form(frame).ok().filter(|form| form.col.is_none())?;
        let (Line { over, value }, None) = line(form.lines?, output) else {
            return None;
        };
        let Body::Term(term) = value else {
            return None;
        };
        let ([value], None, None) = (&term.args[..], &term.weight, &term.measure) else {
            return None;
        };
        let TypedKind::Field(field) = value.kind() else {
            return None;
        };
        let read = self.read(frame, over, field).ok()?;
        let held = self.held(&read);
        let is_it = held.of == read.of && !held.by.is_empty();
        is_it.then(|| rows.names[&held].clone())
    }

    /// The rows with some fields of those that a Lookup finds.
    fn join(&self, lookup: &Frame, wanted: Vec<Want>, rows: &Columns) -> Result<Columns> {
        let FrameKind::Lookup { at, into, .. } = lookup.kind() else {
            unreachable!("it is a Lookup")
        };
        self.join_on(lookup)?;
        let (_, to) = self.ends(lookup);
        let key: Vec<Field> = into
            .key_names()
            .iter()
            .map(|key| whole(into, key))
            .collect();
        let mut needed = wanted.clone();
        needed.extend(key.iter().cloned().map(Want::on_rows));
        let table = self.relation(to, needed, true)?;

        const TABLE: &str = "T";
        let needs = self.needs(lookup);
        let asked = at.iter().map(|name| rows.name(&needs[name]));
        let key = key.iter().map(|field| table.name(field));
        let found = Lookup {
            at: asked.map(|name| FieldRef::new(ROWS, name)).collect(),
            key: key.map(|name| FieldRef::new(TABLE, name)).collect(),
        };
        let top = |frame: &Scheduled| {
            (
                frame.top()[0].role.clone(),
                frame.top()[0].dimension.clone(),
            )
        };
        let ((var, over), (role, _)) = (top(&rows.frame), top(&table.frame));
        let mut columns = Columns {
            frame: rows.frame.clone(),
            names: HashMap::new(),
            sets: rows.sets.clone(),
        };
        let mut outputs: Vec<ScheduledOutput<Expr>> = Vec::new();
        for Want { mut held, .. } in wanted {
            let known = rows.frame.fields().iter().map(|field| &field.name);
            let new = outputs.iter().map(|output| &output.name);
            let taken: Vec<&Name> = known.chain(new).chain([&var]).collect();
            let name = unused_name(&taken, &held.of.1);
            outputs.push(ScheduledOutput {
                name: name.clone(),
                nested: vec![],
                aggregator: None,
                body: copy(&held.of, FieldRef::new(TABLE, &table.names[&held])),
            });
            held.by.insert(0, lookup.clone());
            columns.names.insert(held, name);
        }
        let own = ScheduledSubscript::Var(var.clone());
        columns.frame = Scheduled::statement(ScheduledStatement {
            extends: Some(ROWS.into()),
            vars: vec![(var.clone(), over)],
            inputs: vec![
                ScheduledInput {
                    name: ROWS.into(),
                    frame: rows.frame.clone(),
                    at: [(var.clone(), own)].into(),
                },
                ScheduledInput {
                    name: TABLE.into(),
                    frame: table.frame,
                    at: [(role, ScheduledSubscript::Lookup(found))].into(),
                },
            ],
            top: vec![(var.clone(), Target::Var(var))],
            outputs,
        })?;
        Ok(columns)
    }

    /// What some outputs need of the rows.
    fn wants<'n>(
        &self,
        frame: &Frame,
        outputs: impl IntoIterator<Item = &'n Name>,
    ) -> Result<Vec<Want>> {
        let form = self.form(frame)?;
        let cols = form.col.as_ref().map(|(_, cols)| cols);
        let reads = self.reads(frame, outputs)?;
        let reads = reads.iter().map(|read| self.held(read));
        reads
            .filter(|held| !held.by.is_empty() || !self.is_small(&held.of.0))
            .map(|held| self.want(held, cols))
            .collect()
    }

    fn want(&self, held: Held, cols: Option<&Dimension>) -> Result<Want> {
        let varies = held.by.is_empty() && self.role(&held.of.0, true)?.is_some();
        Ok(Want {
            held,
            cols: cols.filter(|_| varies).cloned(),
        })
    }

    /// The rows that a filter or a sort makes.
    fn made_rows(&self, made: &Frame, mut wanted: Vec<Want>, cut: bool) -> Result<Columns> {
        let (of, _) = made.made_from().expect("a filter or a sort");
        let (_, parent) = of.only_role()?;
        for of in self.needs(made).into_values() {
            if self.is_small(&of.0) {
                return not_built(made, "a filter of rows by a value that is the same for all");
            }
            wanted.push(Want::on_rows(of));
        }
        let mut columns = self.relation(parent, wanted, cut)?;
        (columns.frame, _) = self.make(made, &columns)?;
        Ok(columns)
    }

    /// The groups that a Group makes, and what some frames reduce by it.
    fn groups(&self, groups: &Frame, mut frames: Vec<(&Frame, Vec<Name>)>) -> Result<Columns> {
        if groups.key_names().is_empty() {
            return not_built(groups, "one group for all rows");
        }
        let of = groups.given().expect("a Group is of a frame");
        let mut wanted = Vec::new();
        for by in self.needs(groups).into_values() {
            if self.is_small(&by.0) {
                return not_built(groups, "groups by a value that is the same for all rows");
            }
            wanted.push(Want::on_rows(by));
        }
        frames.sort_by_key(|(frame, _)| self.frames.iter().position(|other| other == frame));
        let mut cols = None;
        for (i, (frame, outputs)) in frames.iter_mut().enumerate() {
            let own = self.form(frame)?.col.map(|(_, cols)| cols);
            if i > 0 && own != cols {
                return not_built(frame, "reductions by one Group at two sets of columns");
            }
            cols = own;
            in_order(frame, outputs);
            wanted.extend(self.wants(frame, &*outputs)?);
        }
        let (length, stored) = self.grouped_on(groups);
        let cuts = self.cuts.get(&stored);
        let cut = cuts.is_some_and(|cuts| cuts.by.len() <= length);
        let rows = self.relation(of.only_role()?.1, wanted, cut)?;
        self.compute(&frames, Some(&rows), Gives::Groups(groups))
    }

    fn stored_rows(&self, over: &Dimension, wanted: &[Want], cut: bool) -> Result<Columns> {
        let mut frames: Vec<&Frame> = Vec::new();
        for want in wanted {
            if !frames.contains(&&want.held.of.0) {
                frames.push(&want.held.of.0);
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
            for want in wanted.iter().filter(|want| want.held.of.0 == *frame) {
                let name = &want.held.of.1;
                if !fields.contains(name) {
                    fields.push(name.clone());
                }
                names.insert(want.held.clone(), name.clone());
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
        let read = Scheduled::read(&[&role], parts)?;
        let cuts = self.cuts.get(over).filter(|_| cut);
        let frame = match cuts {
            Some(cuts) => read.cut(cuts.clone())?,
            None => read,
        };
        Ok(Columns { frame, names, sets })
    }

    /// The rows with the entries that one statement makes of what is stored in strips, and some fields of
    /// their own.
    fn dense_rows(
        &self,
        over: &Dimension,
        wanted: &[Want],
        mut dense: Vec<(&Frame, Vec<Name>)>,
    ) -> Result<Columns> {
        let (frame, mut outputs) = dense.remove(0);
        if !dense.is_empty() {
            return not_built(frame, "two frames of dense calls in one pass");
        }
        let mut joins = self.frames.iter().filter(|frame| match frame.kind() {
            FrameKind::Lookup { into, .. } => !is_points(into),
            _ => false,
        });
        let is_joined = joins.any(|lookup| {
            let (from, into) = self.ends(lookup);
            self.is_joined(into) && [from, into].iter().any(|end| self.stored(end) == *over)
        });
        if is_joined {
            return not_built(frame, "a lookup in a large table next to dense calls");
        }
        let FrameKind::Index(statement) = frame.kind() else {
            unreachable!("lines write it")
        };
        in_order(frame, &mut outputs);
        let parts = statement.outputs.iter().map(|output| output.lines.len());
        let count = parts.clone().max().unwrap_or_default();
        if parts.clone().any(|parts| parts != count) {
            return not_built(frame, "dense calls with a field that fewer lines write");
        }
        let branches = (0..count).map(|i| self.branch(frame, statement, i));
        let branches = branches.collect::<Result<Vec<Branched>>>()?;

        // The rows, with the loci that the reference blocks are found by.
        let mut fields: Vec<Field> = Vec::new();
        let on_rows = wanted.iter().map(|want| want.held.of.clone());
        let loci = branches.iter().filter_map(|branch| branch.locus.clone());
        for field in on_rows.clone().chain(loci.clone().map(|(field, _)| field)) {
            if !fields.contains(&field) {
                fields.push(field);
            }
        }
        let rows = self.stored_over(over)?;
        if fields.iter().any(|(of, _)| of != rows) || rows.roles().len() > 1 {
            return not_built(frame, "dense calls next to stored entries");
        }
        let mut names: Vec<Name> = fields.into_iter().map(|(_, name)| name).collect();
        in_order(rows, &mut names);
        if names.is_empty() {
            // One field is enough to list them.
            names.extend(rows.fields().next().map(|(name, _)| name.clone()));
        }
        let in_strips = |stored: &Frame, fields: Vec<Name>| {
            in_strips(self.metadata, self.limits, frame, stored, fields)
        };
        let sites = in_strips(rows, names.clone())?;
        let [strip, row] = [0, 1].map(|i| sites.top()[i].clone());
        let var = |name: &Name| ScheduledSubscript::Var(name.clone());

        // The rows of each strip, as lists.
        let list = |name: &Name, body| ScheduledOutput {
            name: name.clone(),
            nested: vec![(row.role.clone(), row.role.clone())],
            aggregator: None,
            body,
        };
        let copy_of = |name: &Name| copy(&(rows.clone(), name.clone()), FieldRef::new(ROWS, name));
        let mut lists: Vec<_> = names.iter().map(|name| list(name, copy_of(name))).collect();
        let unused_in = |lists: &[ScheduledOutput<Expr>], name: &str| {
            let taken = lists.iter().map(|list| &list.name);
            let taken = taken.chain([&strip.role, &row.role]);
            unused_name(&taken.collect::<Vec<_>>(), name)
        };
        let mut places: Vec<((Field, Dimension), Name)> = Vec::new();
        for (locus, genome) in loci {
            let known = (locus.clone(), genome.clone());
            if places.iter().all(|(other, _)| *other != known) {
                let name = unused_in(&lists, &format!("at_{}", locus.1));
                let body = ScheduledBody::Point(FieldRef::new(ROWS, &locus.1), genome);
                lists.push(list(&name, body));
                places.push((known, name));
            }
        }
        let on_strips = |top: Vec<(Name, Target)>, with_cols: Option<&(Name, Dimension)>| {
            let vars = [&strip, &row].map(|top| (top.role.clone(), top.dimension.clone()));
            ScheduledStatement {
                extends: None,
                vars: vars.into_iter().chain(with_cols.cloned()).collect(),
                inputs: vec![],
                top,
                outputs: vec![],
            }
        };
        let of_strip = || vec![(strip.role.clone(), Target::Var(strip.role.clone()))];
        let input = |name: &str, frame: &Scheduled, at: Vec<(&Name, ScheduledSubscript)>| {
            let at = at.into_iter().map(|(role, at)| (role.clone(), at));
            ScheduledInput {
                name: name.into(),
                frame: frame.clone(),
                at: at.collect(),
            }
        };
        let here = [&strip.role, &row.role].map(|role| (role, var(role)));
        let packed = Scheduled::statement(ScheduledStatement {
            inputs: vec![input(ROWS, &sites, here.to_vec())],
            outputs: lists,
            ..on_strips(of_strip(), None)
        })?;

        // A tile for each strip, from what the lines send to it.
        let (_, cols) = self.role(frame, true)?.expect("entries have columns");
        let col = unused_name(&[&strip.role, &row.role], cols.label());
        let of_cols = (col.clone(), cols.clone());
        let mut inputs = vec![input(ROWS, &packed, here.to_vec())];
        for (i, branch) in branches.iter().enumerate() {
            let mut fields: Vec<Name> = Vec::new();
            for output in &outputs {
                let (line, _) = line_of(statement, i, output);
                fields.extend(
                    line.value
                        .fields_read()
                        .into_iter()
                        .map(|field| field.field),
                );
            }
            in_order(&branch.frame, &mut fields);
            fields.dedup();
            let stored = in_strips(&branch.frame, fields)?;
            // The reference blocks are read at the points of the rows, and the calls at the rows themselves.
            let at_row = match &branch.locus {
                Some(locus) => {
                    let place = places.iter().find(|(known, _)| known == locus);
                    let (_, place) = place.expect("each has one");
                    ScheduledSubscript::Through(FieldRef::new(ROWS, place))
                }
                None => var(&row.role),
            };
            let along = stored
                .fields()
                .iter()
                .find_map(|field| field.nested.first());
            let ([of_strip, of_col], Some((along, _))) = (stored.top(), along) else {
                return not_built(frame, "dense calls from what is not in lists");
            };
            let at = vec![
                (&of_strip.role, var(&strip.role)),
                (&of_col.role, var(&col)),
                (along, at_row),
            ];
            inputs.push(input(&format!("V{}", i + 1), &stored, at));
        }
        let mut names_of: HashMap<Held, Name> = HashMap::new();
        let mut tiles: Vec<ScheduledOutput<Expr>> = Vec::new();
        for output in &outputs {
            let terms = (0..branches.len()).map(|i| {
                let Body::Term(term) = &line_of(statement, i, output).0.value else {
                    unreachable!("no aggregator combines coordinates")
                };
                let renamed = |expr: &TypedExpr| {
                    expr.rename(&|field| FieldRef::new(&format!("V{}", i + 1), &field.field))
                };
                Term {
                    args: term.args.iter().map(renamed).collect(),
                    weight: term.weight.as_ref().map(renamed),
                    measure: term.measure.clone(),
                }
            });
            let known = packed.fields().iter().map(|field| &field.name);
            let known = known.chain(tiles.iter().map(|tile| &tile.name));
            let known = known.chain([&strip.role, &row.role, &col]);
            let name = unused_name(&known.collect::<Vec<_>>(), output);
            names_of.insert((frame.clone(), output.clone()).into(), name.clone());
            let nested = [&row.role, &col].map(|role| (role.clone(), role.clone()));
            tiles.push(ScheduledOutput {
                name,
                nested: nested.to_vec(),
                aggregator: line_of(statement, 0, output).1.cloned(),
                body: ScheduledBody::Branches(terms.collect()),
            });
        }
        let copies = tiles.iter().map(|tile| ScheduledOutput {
            name: tile.name.clone(),
            nested: vec![(col.clone(), col.clone())],
            aggregator: None,
            body: ScheduledBody::Term(Term::value(Expr::field(ROWS, &tile.name))),
        });
        let mut opened: Vec<_> = copies.collect();
        let tiles = Scheduled::statement(ScheduledStatement {
            extends: Some(ROWS.into()),
            inputs,
            outputs: tiles,
            ..on_strips(of_strip(), Some(&of_cols))
        })?;

        // The rows again. One field is enough to list them.
        let mut on_rows: Vec<Field> = on_rows.collect();
        on_rows.sort_by_key(|(_, name)| names.iter().position(|other| other == name));
        if on_rows.is_empty() {
            on_rows.extend(names.first().map(|name| (rows.clone(), name.clone())));
        }
        for field in on_rows {
            opened.push(ScheduledOutput {
                name: field.1.clone(),
                nested: vec![],
                aggregator: None,
                body: copy(&field, FieldRef::new(ROWS, &field.1)),
            });
            let name = field.1.clone();
            names_of.insert(field.into(), name);
        }
        let every = here.into_iter().chain([(&col, var(&col))]);
        let out = Target::Flat {
            block: strip.role.clone(),
            place: row.role.clone(),
        };
        let top = vec![(row.role.clone(), out)];
        let frame = Scheduled::statement(ScheduledStatement {
            inputs: vec![input(ROWS, &tiles, every.collect())],
            outputs: opened,
            ..on_strips(top, Some(&of_cols))
        })?;
        Ok(Columns {
            frame,
            names: names_of,
            sets: vec![(cols, col)],
        })
    }

    /// What dense calls read with the lines in one place, of all their fields.
    fn branch(&self, frame: &Frame, statement: &Statement, i: usize) -> Result<Branched> {
        let mut found: Option<Branched> = None;
        for output in &statement.outputs {
            let Line { over, value } = &output.lines[i];
            for field in value.fields_read() {
                let Some(read) = self.branched(&Cell::of(over, &field.input)) else {
                    return not_built(frame, "dense calls that read something other than strips");
                };
                if found.get_or_insert_with(|| read.clone()) != &read {
                    return not_built(frame, "dense calls whose fields read different frames");
                }
            }
            let is_kept = over.to.values().all(|at| matches!(at, Subscript::Var(_)));
            if !is_kept || !over.clauses.is_empty() {
                return not_built(frame, "a line that does not write at each row and column");
            }
        }
        match found {
            Some(found) => Ok(found),
            None => not_built(frame, "dense calls that read nothing"),
        }
    }

    fn branched(&self, cell: &Cell) -> Option<Branched> {
        let FrameKind::Read { .. } = cell.frame.kind() else {
            return None;
        };
        let mut locus = None;
        for place in cell.at.values() {
            let Place::Through(asking, index) = place.source() else {
                continue;
            };
            let FrameKind::Lookup { at, into, .. } = asking.frame.kind() else {
                return None;
            };
            let is_at_rows = asking.at.values().all(|at| matches!(at, Place::Var(_)));
            let is_own = asking.frame.own_index() == Some(&index);
            let field = whole(&asking.frame, &at[0]);
            if !is_points(into) || !is_at_rows || !is_own || !is_read(&field) {
                return None;
            }
            locus = Some((field, into.only_role().ok()?.1.clone()));
        }
        Some(Branched {
            frame: cell.frame.clone(),
            locus,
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
    /// are all over the same variables.
    fn compute(
        &self,
        frames: &[(&Frame, Vec<Name>)],
        rows: Option<&Columns>,
        gives: Gives,
    ) -> Result<Columns> {
        let grow = matches!(gives, Gives::TheRows);
        let (of, cols) = match (frames, gives) {
            ([(first, _), ..], _) => (*first, self.form(first)?.col.map(|(_, cols)| cols)),
            ([], Gives::Groups(groups)) => (groups, None),
            ([], _) => unreachable!("there is something to compute"),
        };
        let mut inputs = Inputs::new(self, of, rows, cols.as_ref())?;
        let mut outputs: Vec<ScheduledOutput<Expr>> = Vec::new();
        let mut names = HashMap::new();
        let mut top: Vec<(Name, Target)> = Vec::new();
        let mut key: Vec<Name> = Vec::new();
        match (gives, &inputs.row) {
            (Gives::TheRows, Some((var, _))) => {
                top.push((var.clone(), Target::Var(var.clone())));
            }
            (Gives::Groups(groups), Some(_)) => {
                let needs = self.needs(groups);
                let names_of = rows.expect("groups are of rows");
                key.extend(groups.key_names().iter().cloned());
                let by = key.iter().map(|name| {
                    let field = names_of.name(&needs[name]);
                    names.insert((groups.clone(), name.clone()).into(), name.clone());
                    (name.clone(), FieldRef::new(ROWS, field))
                });
                let target = Target::Group(by.collect());
                top.push((groups.only_role()?.0.clone(), target));
            }
            _ => {}
        }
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
                let (body, aggregator) = match form.lines {
                    None => (self.lookup(frame, &mut inputs)?, None),
                    Some(statement) => {
                        let (Line { over, value }, aggregator) = line(statement, name);
                        let mut reads = HashMap::new();
                        for field in value.fields_read() {
                            let read = self.read(frame, over, &field)?;
                            reads.insert(field, inputs.field(&read)?);
                        }
                        let renamed = |expr: &TypedExpr| expr.rename(&|field| reads[field].clone());
                        let Body::Term(term) = value else {
                            unreachable!("an index field is not built")
                        };
                        let term = Term {
                            args: term.args.iter().map(renamed).collect(),
                            weight: term.weight.as_ref().map(renamed),
                            measure: term.measure.clone(),
                        };
                        (ScheduledBody::Term(term), aggregator.cloned())
                    }
                };
                let mut taken: Vec<&Name> = outputs.iter().map(|output| &output.name).collect();
                taken.extend(top.iter().map(|(role, _)| role).chain(&key));
                let none = [];
                let known = rows.filter(|_| grow).map(|rows| &rows.frame);
                taken.extend(
                    known
                        .map_or(&none[..], |frame| frame.fields())
                        .iter()
                        .map(|f| &f.name),
                );
                let column = unused_name(&taken, name);
                let own = ((*frame).clone(), name.clone());
                names.insert(own.into(), column.clone());
                outputs.push(ScheduledOutput {
                    name: column,
                    nested: match (&inputs.col, &cols) {
                        (Some((var, _)), Some(cols)) if form.keeps(form.col.as_ref()) => {
                            let role = role_of(&sets).unwrap_or_else(|| {
                                let taken = sets.iter().map(|(_, role)| role);
                                let of_rows = inputs.row.iter().map(|(role, _)| role);
                                let of_top = top.iter().map(|(role, _)| role);
                                let taken: Vec<&Name> =
                                    taken.chain(of_rows).chain(of_top).collect();
                                let role = unused_name(&taken, cols.label());
                                sets.push((cols.clone(), role.clone()));
                                role
                            });
                            vec![(role, var.clone())]
                        }
                        _ => vec![],
                    },
                    aggregator,
                    body,
                });
            }
        }
        let extends = grow.then(|| ROWS.into());
        let frame = inputs.statement(extends, top, outputs)?;
        Ok(Columns { frame, names, sets })
    }

    /// The search for the values that a Lookup asks for.
    fn lookup(&self, frame: &Frame, inputs: &mut Inputs) -> Result<ScheduledBody<Expr>> {
        let FrameKind::Lookup { at, into, .. } = frame.kind() else {
            unreachable!("it has no lines")
        };
        let needs = self.needs(frame);
        let at = at.iter().map(|name| inputs.here(&needs[name]));
        let at = at.collect::<Result<_>>()?;
        let (_, over) = into.only_role()?;
        let key = into.key_names().iter().map(|name| {
            let field = whole(into, name);
            let columns = self.small(&field, Some(over))?;
            let input = inputs.whole(&columns.frame);
            Ok(FieldRef::new(&input, columns.name(&field)))
        });
        let key = key.collect::<Result<_>>()?;
        Ok(ScheduledBody::Lookup(Lookup { at, key }))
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

        let every = |frame: &Frame| -> Vec<Name> {
            match frame.own_index() {
                Some(index) => vec![index.clone()],
                None => frame.fields().map(|(name, _)| name.clone()).collect(),
            }
        };
        let frames: Vec<(&Frame, Vec<Name>)> =
            group.iter().map(|frame| (*frame, every(frame))).collect();
        let rows = match form.row {
            Some((_, over)) => {
                let mut wanted = Vec::new();
                for (frame, outputs) in &frames {
                    wanted.extend(self.wants(frame, outputs)?);
                }
                Some(self.relation(&over, wanted, false)?)
            }
            None => None,
        };
        let mut columns = self.compute(&frames, rows.as_ref(), Gives::One)?;
        columns.frame = columns.frame.materialize();
        let mut values = self.values.borrow_mut();
        values.extend(
            group
                .iter()
                .map(|&frame| (frame.clone(), Some(columns.clone()))),
        );
        Ok(columns)
    }

    // Matrices, which have a value for each two columns. There is one row.

    /// What the variables of a statement over two columns are called when it is scheduled. A frame over them
    /// has the roles that the unscheduled one has, in the order of the variables.
    fn square(&self, frame: &Frame) -> Result<Scheduled> {
        if !matches!(frame.kind(), FrameKind::Index(_)) {
            return not_built(frame, "a stored frame over two sets of columns");
        }
        let form = self.form(frame)?;
        let (Some(statement), Some((one, _)), Some((other, _))) =
            (form.lines, &form.col, &form.other)
        else {
            return not_built(frame, "a matrix that is not computed from the rows");
        };
        if form.row.is_some() {
            self.product(frame, statement, [one, other])
        } else {
            self.map_of_square(frame, statement, [one, other])
        }
    }

    /// The roles of a matrix, each with the variable that is written to it, in the order of the variables.
    fn nested(statement: &Statement, vars: [&Name; 2], as_vars: [&Name; 2]) -> Vec<(Name, Name)> {
        let to = &only_loop(statement).expect("a form has one").to;
        let nested = vars.iter().zip(as_vars).map(|(var, new)| {
            let mut roles = to.iter();
            let role = roles.find(|(_, at)| **at == Subscript::Var((*var).clone()));
            let (role, _) = role.expect("the frame is over both");
            (role.clone(), new.clone())
        });
        nested.collect()
    }

    /// `K[][a, b] += dot(F.x[row][a], F.y[row][b])`
    ///
    /// Each worker has one task, which multiplies with all of its threads. A task for each thread would hold
    /// a whole result of its own.
    fn product(&self, frame: &Frame, statement: &Statement, vars: [&Name; 2]) -> Result<Scheduled> {
        let form = self.form(frame)?;
        let (_, over) = form.row.expect("it has rows");
        let (_, cols) = form.col.expect("it has columns");
        let outputs = statement.outputs.iter().map(|output| &output.name);
        let wanted = self.wants(frame, outputs)?;
        let rows = self.relation(&over, wanted, false)?;
        // Those that are stored are at least as many as there are.
        let count = self.metadata.coordinates(&self.stored(&cols)) as u64;
        let bytes = count.saturating_mul(count);
        let bytes = bytes.saturating_mul(size_of::<f64>() as u64);
        if bytes > self.limits.max_held {
            return self.product_of_tiles(frame, statement, vars, &cols, &rows);
        }

        // The rows are an input for each of the two, at the variable of its own.
        let one = Inputs::new(self, frame, Some(&rows), Some(&cols))?;
        let other = one.beside()?;
        let mut sides = [one, other];
        let mut found = Vec::new();
        for Output { name, .. } in &statement.outputs {
            let mut args = Vec::new();
            let (over, values) = self.sides(frame, statement, name, vars)?;
            for (arg, side) in values.iter().zip(&mut sides) {
                args.push(self.renamed(frame, over, arg, side)?);
            }
            found.push((name, args));
        }
        let [one, other] = sides;
        let as_vars = [&one, &other].map(|side| side.col.clone().expect("it has columns").0);
        let nested = Scheduler::nested(statement, vars, as_vars.each_ref());
        let outputs = found.into_iter();
        let outputs = outputs.map(|(name, args)| dot(name, &nested, args));
        let product = one.with(other, outputs.collect())?;
        Ok(product.in_tasks(self.limits.workers))
    }

    /// What is multiplied is stored, and then multiplied:
    ///
    /// ```text
    /// G.x[st, cb][v, c] = F.x[v][c]    # as tiles
    /// K[ca, cb][a, b] += dot(G.x[st, ca][v, a], G.y[st, cb][v, b])    boxes (ca: …, cb: …, st: …)
    /// ```
    ///
    /// If both arguments are the same, `K` is symmetric. Half of its blocks are then computed, and the others
    /// are [read from those](Self::other_half).
    fn product_of_tiles(
        &self,
        frame: &Frame,
        statement: &Statement,
        vars: [&Name; 2],
        cols: &Dimension,
        rows: &Columns,
    ) -> Result<Scheduled> {
        // Both arguments at one variable over the columns, so that one that is there twice is stored once.
        let mut inputs = Inputs::new(self, frame, Some(rows), Some(cols))?;
        let mut stored: Vec<Expr> = Vec::new();
        let mut products = Vec::new();
        for Output { name, .. } in &statement.outputs {
            let mut args = Vec::new();
            let (over, values) = self.sides(frame, statement, name, vars)?;
            for arg in values {
                let arg = self.renamed(frame, over, arg, &mut inputs)?;
                let known = stored.iter().position(|other| *other == arg);
                args.push(known.unwrap_or_else(|| {
                    stored.push(arg);
                    stored.len() - 1
                }));
            }
            products.push((name, args));
        }
        let (of, fields) = Scheduler::entries(rows, inputs, stored)?;
        let (row, col) = (
            &of.top()[0].role,
            &of.field(&fields[0]).expect("it is stored").nested[0].0,
        );

        // The roles are columns of the result, which has these fields too.
        let outputs = statement.outputs.iter().map(|output| &output.name);
        let roles = frame.roles().keys();
        let mut taken: Vec<&Name> = outputs
            .chain(roles)
            .chain(&fields)
            .chain([row, col])
            .collect();
        let strip = unused_name(&taken, "st");
        let block = unused_name(&taken, "cb");
        taken.extend([&strip, &block]);
        let other_block = unused_name(&taken, "cb");
        let other_col = unused_name(&taken, col);
        let tiles = Tiles {
            of: of.clone(),
            fields: fields.clone(),
            rows: self.limits.tile[0],
            cols: self.limits.tile[1],
        };
        let tiles = Scheduled::tiles(tiles, [&strip, &block])?;

        let of_tile = &tiles.fields()[0].nested;
        let [st, cb] = [0, 1].map(|i| tiles.top()[i].dimension.clone());
        let [r, c] = [0, 1].map(|i| of_tile[i].1.clone());
        let input = |name: &str, block_var: &Name, col_var: &Name| {
            let at = [
                (&strip, &strip),
                (&block, block_var),
                (row, row),
                (col, col_var),
            ];
            let at = at.map(|(role, var)| (role.clone(), ScheduledSubscript::Var(var.clone())));
            ScheduledInput {
                name: name.into(),
                frame: tiles.clone(),
                at: at.into(),
            }
        };
        let nested = Scheduler::nested(statement, vars, [col, &other_col]);
        let sides = ["F", "G"];
        let mut inputs = vec![
            input(sides[0], &block, col),
            input(sides[1], &other_block, &other_col),
        ];
        let is_symmetric = products.iter().all(|(_, args)| args[0] == args[1]);
        let numbers = if is_symmetric {
            let grid = c.grid().expect("the columns are cut into blocks");
            Some(Scheduled::blocks(grid)?)
        } else {
            None
        };
        let blocks = [&block, &other_block];
        let is_kept = numbers
            .as_ref()
            .map(|numbers| in_order_of(numbers, blocks, &mut inputs));
        let outputs = products.into_iter().map(|(name, args)| {
            let args = args.into_iter().zip(sides);
            let args = args.map(|(i, side)| Expr::Field(FieldRef::new(side, &fields[i])));
            let mut dot = dot(name, &nested, args.collect());
            if let ScheduledBody::Term(term) = &mut dot.body {
                term.weight = is_kept.clone();
            }
            dot
        });
        // A role over blocks is called after the one over their places: `row_cb` for `row`.
        let mut top = Vec::new();
        for (role, var) in &nested {
            let blocks = if var == col { &block } else { &other_block };
            let role = unused_name(&taken, &format!("{role}_{block}"));
            top.push((role, Target::Var(blocks.clone())));
        }
        let product = Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vec![
                (strip.clone(), st),
                (row.clone(), r),
                (block.clone(), cb.clone()),
                (col.clone(), c.clone()),
                (other_block.clone(), cb),
                (other_col.clone(), c),
            ],
            inputs,
            top,
            outputs: outputs.collect(),
        })?;
        let sizes = [block, other_block, strip].into_iter();
        let sizes: Vec<_> = sizes.zip(self.limits.product_box).collect();
        let product = product.in_boxes(&sizes)?;
        match numbers {
            Some(numbers) => Scheduler::other_half(&product.leave_out()?, &numbers),
            None => Ok(product),
        }
    }

    /// Every block of a symmetric matrix, from those where the first block does not come after the second:
    ///
    /// ```text
    /// K[ca, cb][a, b] = if i[ca] <= i[cb] then H[ca, cb][a, b] else H[cb, ca][b, a]
    /// ```
    fn other_half(half: &Scheduled, numbers: &Scheduled) -> Result<Scheduled> {
        let [one, other] = half.top() else {
            unreachable!("it has a row for each two blocks")
        };
        let blocks = [&one.role, &other.role];
        // The fields can have the two roles in either order.
        let place_in = |block: &Name| {
            let mut nested = half.fields()[0].nested.iter();
            let role = nested.find(|(role, _)| half.depends_on(role) == [block.clone()]);
            role.expect("each block has its places")
        };
        let places = blocks.map(place_in);
        let read = |name: &str, order: [usize; 2]| {
            let at = [blocks, places.map(|(role, _)| role)].into_iter();
            let at = at.flat_map(|roles| {
                let vars = order.map(|i| ScheduledSubscript::Var(roles[i].clone()));
                roles.map(Name::clone).into_iter().zip(vars)
            });
            ScheduledInput {
                name: name.into(),
                frame: half.clone(),
                at: at.collect(),
            }
        };
        let mut inputs = vec![read("F", [0, 1]), read("G", [1, 0])];
        let is_there = in_order_of(numbers, blocks, &mut inputs);
        let outputs = half.fields().iter().map(|field| {
            let [there, mirrored] =
                ["F", "G"].map(|input| Expr::Field(FieldRef::new(input, &field.name)));
            let nested = field.nested.iter();
            ScheduledOutput {
                name: field.name.clone(),
                nested: nested
                    .map(|(role, _)| (role.clone(), role.clone()))
                    .collect(),
                aggregator: None,
                body: ScheduledBody::Term(Term::value(Expr::if_else(
                    is_there.clone(),
                    there,
                    mirrored,
                ))),
            }
        });
        let vars = half.top().iter();
        let vars = vars.map(|top| (top.role.clone(), top.dimension.clone()));
        let nested = places.map(|(role, over)| (role.clone(), over.clone()));
        Ok(Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: vars.chain(nested).collect(),
            top: blocks
                .map(|var| (var.clone(), Target::Var(var.clone())))
                .into(),
            outputs: outputs.collect(),
            inputs,
        })?)
    }

    /// A relation that has these entries, and what each is called in it: the rows, if they are all fields that
    /// it has at these columns, or a statement that computes them.
    fn entries(
        rows: &Columns,
        inputs: Inputs,
        wanted: Vec<Expr>,
    ) -> Result<(Scheduled, Vec<Name>)> {
        let (row, _) = inputs.row.clone().expect("they are entries of rows");
        let (col, _) = inputs.col.clone().expect("they are entries of columns");
        let of_rows = &inputs.inputs[0];
        let there = wanted.iter().map(|entry| {
            let Expr::Field(field) = entry else {
                return None;
            };
            let field = Some(field).filter(|field| field.input == of_rows.name)?;
            let [(role, _)] = &rows.frame.field(&field.field)?.nested[..] else {
                return None;
            };
            let is_here = of_rows.at.get(role) == Some(&ScheduledSubscript::Var(col.clone()));
            is_here.then(|| field.field.clone())
        });
        if let Some(fields) = there.collect::<Option<Vec<Name>>>() {
            return Ok((rows.frame.clone(), fields));
        }
        let names = (0..wanted.len()).map(|i| unused_name(&[&row, &col], &format!("x{i}")));
        let names: Vec<Name> = names.collect();
        let outputs = names
            .iter()
            .zip(wanted)
            .map(|(name, entry)| ScheduledOutput {
                name: name.clone(),
                nested: vec![(col.clone(), col.clone())],
                aggregator: None,
                body: ScheduledBody::Term(Term::value(entry)),
            });
        let outputs = outputs.collect();
        let entries = inputs.statement(None, vec![(row.clone(), Target::Var(row))], outputs)?;
        Ok((entries, names))
    }

    /// What a dot is over, and its arguments: the one along the first variable and the one along the other. `dot` does not
    /// mind which comes first. One that does not vary is whichever is left.
    fn sides<'s>(
        &self,
        frame: &Frame,
        statement: &'s Statement,
        output: &Name,
        vars: [&Name; 2],
    ) -> Result<(&'s Loop, [&'s TypedExpr; 2])> {
        let Line { over, value } = line(statement, output).0;
        let Body::Term(term) = value else {
            unreachable!("an index field is not built")
        };
        let places = term.args.iter();
        let places = places.map(|arg| self.side(over, arg, vars));
        let places: Option<Vec<Option<usize>>> = places.collect();
        let [x, y] = &term.args[..] else {
            unreachable!("a dot has two arguments")
        };
        match places.as_deref() {
            Some([Some(0) | None, Some(1) | None]) => Ok((over, [x, y])),
            Some([Some(1) | None, Some(0) | None]) => Ok((over, [y, x])),
            _ => not_built(frame, "a dot of values that vary along the same columns"),
        }
    }

    /// An expression of a line over this loop, as one of these inputs.
    fn renamed(
        &self,
        frame: &Frame,
        over: &Loop,
        expr: &TypedExpr,
        inputs: &mut Inputs,
    ) -> Result<Expr> {
        let mut reads = HashMap::new();
        for field in expr.fields_read() {
            let read = self.read(frame, over, &field)?;
            reads.insert(field, inputs.field(&read)?);
        }
        Ok(expr.rename(&|field| reads[field].clone()))
    }

    /// Which of two variables over the columns an expression varies along, if it is one of them at most.
    /// `None` if it is both.
    fn side(&self, over: &Loop, expr: &TypedExpr, vars: [&Name; 2]) -> Option<Option<usize>> {
        let mut side = None;
        for field in expr.fields_read() {
            let cell = Cell::of(over, &field.input);
            let (cell, _) = cell.found(&field.field);
            for var in cell.vars() {
                if let Some(i) = vars.iter().position(|other| *other == var) {
                    if side.is_some_and(|side| side != i) {
                        return None;
                    }
                    side = Some(i);
                }
            }
        }
        Some(side)
    }

    /// `M[][a, b] = f(K.x[][a, b], V.y[])`, or the same for each tile of `K`.
    fn map_of_square(
        &self,
        frame: &Frame,
        statement: &Statement,
        vars: [&Name; 2],
    ) -> Result<Scheduled> {
        // What a block is called, which is a column of the result and a variable.
        let taken = statement.outputs.iter().map(|output| &output.name);
        let taken = taken.chain(frame.roles().keys()).chain(vars);
        let taken: Vec<&Name> = taken.collect();
        let block = |role: &Name| unused_name(&taken, role);
        let mut inputs: Vec<ScheduledInput> = Vec::new();
        let mut outputs = Vec::new();
        let mut squares: Vec<(Frame, Scheduled)> = Vec::new();
        for Output { name, .. } in &statement.outputs {
            let Line { over, value } = line(statement, name).0;
            let Body::Term(term) = value else {
                unreachable!("an index field is not built")
            };
            let mut reads = HashMap::new();
            for field in term.args[0].fields_read() {
                let cell = Cell::of(over, &field.input);
                let (cell, of) = cell.found(&field.field);
                let (input, of) = if self.is_square(&cell.frame) {
                    let known = squares.iter().find(|(known, _)| *known == cell.frame);
                    let square = match known {
                        Some((_, square)) => square.clone(),
                        None => self.square(&cell.frame)?,
                    };
                    let known = squares.iter().find(|(_, known)| *known != square);
                    if known.is_some() && !square.top().is_empty() {
                        return not_built(frame, "a matrix computed from two in blocks");
                    }
                    squares.push((cell.frame.clone(), square.clone()));
                    let at = cell.at.iter().map(|(role, at)| match at {
                        Place::Var(var) => {
                            Some((role.clone(), ScheduledSubscript::Var(var.clone())))
                        }
                        Place::Through(..) => None,
                    });
                    let blocks = square.top().iter().map(|top| {
                        let var = ScheduledSubscript::Var(block(&top.role));
                        Some((top.role.clone(), var))
                    });
                    let Some(at) = at.chain(blocks).collect() else {
                        return not_built(frame, "a gather from a matrix");
                    };
                    (add(&mut inputs, "V", &square, at), of)
                } else if cell.frame.roles().is_empty() && is_computed(&cell.frame) {
                    let value = self.value(&cell.frame)?;
                    let of = value.name(&(cell.frame.clone(), of)).clone();
                    (add(&mut inputs, "V", &value.frame, BTreeMap::new()), of)
                } else {
                    return not_built(frame, "a matrix next to a value for each column");
                };
                reads.insert(field, FieldRef::new(&input, &of));
            }
            let value = term.args[0].rename(&|field| reads[field].clone());
            outputs.push(ScheduledOutput {
                name: name.clone(),
                nested: Scheduler::nested(statement, vars, vars),
                aggregator: None,
                body: ScheduledBody::Term(Term::value(value)),
            });
        }
        let Some((_, square)) = squares.first() else {
            return not_built(frame, "a matrix that is computed from no other");
        };
        let blocks = square.top().iter();
        let blocks = blocks.map(|top| (block(&top.role), top.dimension.clone()));
        let top = blocks.clone();
        let over = square.fields()[0].nested[0].1.clone();
        let nested = vars.map(|var| (var.clone(), over.clone()));
        Ok(Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: blocks.chain(nested).collect(),
            inputs,
            top: top
                .map(|(var, _)| (var.clone(), Target::Var(var)))
                .collect(),
            outputs,
        })?)
    }

    /// The small frame that has a field at some columns.
    fn small(&self, field: &Field, cols: Option<&Dimension>) -> Result<Columns> {
        let (frame, _) = field;
        let is_computed = is_computed(frame);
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
            let name = rows.name(field);
            names.insert(field.clone().into(), name.clone());
            outputs.push((name.clone(), copy(field, FieldRef::new(ROWS, name))));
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
            outputs.push((at, ScheduledBody::Index(place)));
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
                at: [(var.clone(), ScheduledSubscript::Var(var.clone()))].into(),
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
                .map(|field| (field.clone().into(), field.1.clone()))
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
            outputs.push(output(&name, copy(field, inputs.here(field)?)));
            names.insert(field.clone().into(), name);
        }
        let lists = self.lists(cols)?;
        let mut places = Vec::new();
        for (into, at) in lists.places.iter().filter(|(into, _)| into != cols) {
            let of_lists = inputs.read(&lists.columns.frame, at, None);
            let taken: Vec<&Name> = outputs.iter().map(|output| &output.name).collect();
            let place = unused_name(&taken, "at");
            let through = Subscript::Through(FieldRef::new(&of_lists, at));
            outputs.push(output(&place, ScheduledBody::Index(through)));
            places.push((into.clone(), place));
        }
        let top = inputs.col.iter();
        let top = top.map(|(var, _)| (var.clone(), Target::Var(var.clone())));
        let top = top.collect();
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
        if self.is_square(result) {
            return self.square(result);
        }
        let (row, col) = (self.role(result, false)?, self.role(result, true)?);
        let cols = col.as_ref().map(|(_, cols)| cols);
        let rows = match &row {
            Some((_, over)) => {
                let fields = result.fields();
                let wanted = fields.map(|(name, _)| self.want(whole(result, name).into(), cols));
                Some(self.relation(over, wanted.collect::<Result<_>>()?, false)?)
            }
            None => None,
        };
        let mut inputs = Inputs::new(self, result, rows.as_ref(), cols)?;
        let mut outputs = Vec::new();
        for (name, _) in result.fields() {
            let read = inputs.here(&whole(result, name))?;
            outputs.push(ScheduledOutput {
                name: name.clone(),
                // With rows, the columns stay in lists.
                nested: match (&row, &col, &inputs.col) {
                    (Some(_), Some((role, _)), Some((var, _))) => vec![(role.clone(), var.clone())],
                    _ => vec![],
                },
                aggregator: None,
                body: ScheduledBody::Term(Term::value(Expr::Field(read))),
            });
        }
        let top = match (&row, &col, &inputs.row, &inputs.col) {
            (Some((role, _)), _, Some((var, _)), _)
            | (None, Some((role, _)), _, Some((var, _))) => {
                vec![(role.clone(), Target::Var(var.clone()))]
            }
            _ => vec![],
        };
        inputs.statement(None, top, outputs)
    }
}

/// How a frame is stored in strips, and how many there are. `of` is the frame that needs it.
fn strips(metadata: &dyn Metadata, of: &Frame, stored: &Frame) -> Result<(Layout, usize)> {
    match metadata.strips(stored) {
        Some(strips) => Ok(strips),
        None => not_built(of, "strips of what is not stored in them"),
    }
}

/// Some fields of a frame that is stored in strips. A partition has whole strips, and about as many as another.
fn in_strips(
    metadata: &dyn Metadata,
    limits: Limits,
    of: &Frame,
    stored: &Frame,
    fields: Vec<Name>,
) -> Result<Scheduled> {
    let (layout, strips) = strips(metadata, of, stored)?;
    let partitions = limits.partitions.clamp(1, strips.max(1));
    Ok(Scheduled::strips(ReadStrips {
        frame: stored.clone(),
        fields,
        layout,
        counts: stored_frame(metadata, stored).counts,
        cuts: (1..partitions).map(|i| i * strips / partitions).collect(),
    })?)
}

/// A field of a frame, where filters, sorts and frames that only copy it are taken out. A copy of what
/// a Lookup found is computed there.
fn whole(frame: &Frame, field: &Name) -> Field {
    let roles = frame.roles().keys();
    let cell = Cell {
        frame: frame.clone(),
        at: roles
            .map(|role| (role.clone(), Place::Var(role.clone())))
            .collect(),
    };
    let (cell, name) = cell.found(field);
    (cell.frame, name)
}

/// `K.name[..][nested] += dot(args)`
fn dot(name: &Name, nested: &[(Name, Name)], args: Vec<Expr>) -> ScheduledOutput<Expr> {
    ScheduledOutput {
        name: name.clone(),
        nested: nested.to_vec(),
        aggregator: Some("dot".into()),
        body: ScheduledBody::Term(Term::of(args)),
    }
}

/// `B.i[one] <= B.i[other]`: whether a block does not come after another. It adds what it reads to the
/// inputs.
fn in_order_of(blocks: &Scheduled, vars: [&Name; 2], inputs: &mut Vec<ScheduledInput>) -> Expr {
    let numbers = ["A", "B"].into_iter().zip(vars).map(|(name, var)| {
        let role = blocks.top()[0].role.clone();
        inputs.push(ScheduledInput {
            name: name.into(),
            frame: blocks.clone(),
            at: [(role, ScheduledSubscript::Var(var.clone()))].into(),
        });
        Expr::Field(FieldRef::new(name, &blocks.fields()[0].name))
    });
    Expr::Apply("<=".into(), numbers.collect())
}

fn is_read((frame, _): &Field) -> bool {
    matches!(frame.kind(), FrameKind::Read { .. })
}

const ONLY_ENTRIES: &str = "a dimension that only the entries list";

/// The key that the coordinates of a stored dimension are sorted by.
fn stored_key(dimension: &Dimension) -> &[Name] {
    match dimension.kind() {
        DimensionKind::Discrete {
            key: Key::Fields(key),
            ..
        } => key,
        _ => &[],
    }
}

/// Up to one key less than `partitions`, spread evenly over those that a file starts with. The first
/// `length` fields of each are not those of a row before it, and none is `NA`.
fn edges(files: &[[Vec<Value>; 2]], length: usize, partitions: usize) -> Vec<Vec<Value>> {
    let pairs = files.windows(2);
    let edges = pairs.filter_map(|pair| {
        let (before, from) = (&pair[0][1][..length], &pair[1][0][..length]);
        let is_edge = key_order(before, from).is_lt() && !from.contains(&Value::NA);
        is_edge.then(|| from.to_vec())
    });
    let edges: Vec<_> = edges.collect();
    let count = edges.len().min(partitions.saturating_sub(1));
    let place = |i: usize| (i * (edges.len() + 1)).div_ceil(count + 1) - 1;
    (1..=count).map(|i| edges[place(i)].clone()).collect()
}

/// What is known of a frame in a list, which starts empty.
fn of_frame<'l, 'a, T>(
    known: &'l mut Vec<(&'a Frame, Vec<T>)>,
    frame: &'a Frame,
) -> &'l mut Vec<T> {
    let place = known.iter().position(|(other, _)| *other == frame);
    let place = place.unwrap_or_else(|| {
        known.push((frame, vec![]));
        known.len() - 1
    });
    &mut known[place].1
}

/// Put some fields of a frame in the order it has them.
fn in_order(frame: &Frame, fields: &mut [Name]) {
    fields.sort_by_key(|name| frame.fields().position(|(other, _)| other == name));
}

/// An output that is a copy of a field, which is now read as `from`.
fn copy((frame, name): &Field, from: FieldRef) -> ScheduledBody<Expr> {
    match frame.field(name) {
        Some(FieldType::Index(_)) => ScheduledBody::Index(Subscript::Through(from)),
        _ => ScheduledBody::Term(Term::value(Expr::Field(from))),
    }
}

/// What a statement calls the relation it is over.
const ROWS: &str = "F";

/// The input of a statement that reads a frame at these places, which is added if there is none.
fn add(
    inputs: &mut Vec<ScheduledInput>,
    prefix: &str,
    frame: &Scheduled,
    at: BTreeMap<Name, ScheduledSubscript>,
) -> Name {
    let known = inputs.iter();
    let mut known = known.filter(|input| input.frame == *frame && input.at == at);
    if let Some(input) = known.next() {
        return input.name.clone();
    }
    let name = Name::from(format!("{prefix}{}", inputs.len()));
    inputs.push(ScheduledInput {
        name: name.clone(),
        frame: frame.clone(),
        at,
    });
    name
}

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
    /// What it calls the rows, and what the names of the others start with.
    names: [&'static str; 2],
    inputs: Vec<ScheduledInput>,
    /// The sets of columns that entries are gathered from.
    gathered: Vec<Dimension>,
    /// Those whose whole lists a Lookup searches.
    whole: Vec<Name>,
}

impl<'s, 'a> Inputs<'s, 'a> {
    fn new(
        scheduler: &'s Scheduler<'a>,
        of: &'s Frame,
        rows: Option<&'s Columns>,
        cols: Option<&'s Dimension>,
    ) -> Result<Inputs<'s, 'a>> {
        Inputs::named(scheduler, of, rows, cols, [ROWS, "V"], None)
    }

    /// The inputs of the same statement at a second variable over the columns.
    fn beside(&self) -> Result<Inputs<'s, 'a>> {
        let (var, _) = self.col.as_ref().expect("it has columns");
        let names = ["G", "W"];
        Inputs::named(
            self.scheduler,
            self.of,
            self.rows,
            self.cols,
            names,
            Some(var),
        )
    }

    fn named(
        scheduler: &'s Scheduler<'a>,
        of: &'s Frame,
        rows: Option<&'s Columns>,
        cols: Option<&'s Dimension>,
        names: [&'static str; 2],
        taken: Option<&Name>,
    ) -> Result<Inputs<'s, 'a>> {
        let row = rows.map(|rows| {
            let top = &rows.frame.top()[0];
            (top.role.clone(), top.dimension.clone())
        });
        let col = match cols {
            None => None,
            Some(cols) => {
                let taken: Vec<&Name> = row.iter().map(|(name, _)| name).chain(taken).collect();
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
            names,
            inputs: vec![],
            gathered: vec![],
            whole: vec![],
        };
        if let Some(rows) = rows {
            let (var, _) = inputs.row.as_ref().expect("there are rows");
            let at = [(var.clone(), ScheduledSubscript::Var(var.clone()))].into();
            inputs.inputs.push(ScheduledInput {
                name: names[0].into(),
                frame: rows.frame.clone(),
                at,
            });
        }
        Ok(inputs)
    }

    /// The input that has a field of a small frame. Its list is read at the column variable, or at what an
    /// index field holds.
    fn read(&mut self, frame: &Scheduled, field: &Name, by: Option<&FieldRef>) -> Name {
        let nested = &frame.field(field).expect("it has the field").nested;
        let at = nested.iter().filter_map(|(role, over)| match by {
            Some(by) => Some((role.clone(), ScheduledSubscript::Through(by.clone()))),
            None => Some((role.clone(), self.at_col(over)?)),
        });
        let at: BTreeMap<Name, ScheduledSubscript> = at.collect();
        let agrees = |input: &&mut ScheduledInput| {
            let is_same = |(role, at)| input.at.get(role).is_none_or(|known| known == at);
            input.frame == *frame && !self.whole.contains(&input.name) && at.iter().all(is_same)
        };
        if let Some(input) = self.inputs.iter_mut().find(agrees) {
            input.at.extend(at);
            return input.name.clone();
        }
        self.add(frame, at)
    }

    /// The column variable, if this is what it is over.
    fn at_col(&self, over: &Dimension) -> Option<ScheduledSubscript> {
        let (var, cols) = self.col.as_ref()?;
        (over == cols).then(|| ScheduledSubscript::Var(var.clone()))
    }

    /// The input that has the whole lists of a small frame.
    fn whole(&mut self, frame: &Scheduled) -> Name {
        let mut inputs = self.inputs.iter();
        let is_it =
            |input: &&ScheduledInput| input.frame == *frame && self.whole.contains(&input.name);
        if let Some(input) = inputs.find(is_it) {
            return input.name.clone();
        }
        let name = self.add(frame, BTreeMap::new());
        self.whole.push(name.clone());
        name
    }

    fn add(&mut self, frame: &Scheduled, at: BTreeMap<Name, ScheduledSubscript>) -> Name {
        let name = Name::from(format!("{}{}", self.names[1], self.inputs.len()));
        self.inputs.push(ScheduledInput {
            name: name.clone(),
            frame: frame.clone(),
            at,
        });
        name
    }

    fn field(&mut self, read: &Read) -> Result<FieldRef> {
        let At::Found(into, by) = &read.at else {
            return self.here(&read.of);
        };
        if self.scheduler.is_joined(into) {
            let held = self.scheduler.held(read);
            let rows = self.rows.expect("a join is of rows");
            return Ok(FieldRef::new(self.names[0], &rows.names[&held]));
        }
        let by = self.field(by)?;
        let columns = self.scheduler.small(&read.of, Some(into))?;
        let field = columns.name(&read.of);
        let input = self.read(&columns.frame, field, Some(&by));
        Ok(FieldRef::new(&input, field))
    }

    /// A field at the variables of the statement.
    fn here(&mut self, read: &Field) -> Result<FieldRef> {
        match self.rows {
            Some(rows) if !self.scheduler.is_small(&read.0) => {
                let name = rows.name(read);
                let field = rows.frame.field(name).expect("it has the field");
                if let [(role, over)] = &field.nested[..] {
                    let mut sets = rows.sets.iter();
                    let (set, _) = sets.find(|(_, other)| other == role).expect("its columns");
                    if Some(set) == self.cols {
                        let at = self.at_col(over).expect("it is over these columns");
                        self.inputs[0].at.insert(role.clone(), at);
                    } else if !self.gathered.contains(set) {
                        self.gather(set, role)?;
                    }
                }
                Ok(FieldRef::new(self.names[0], name))
            }
            _ => self.small(read),
        }
    }

    /// Read the entries that the rows have at a set of columns at those of the statement, which came
    /// from it.
    fn gather(&mut self, set: &Dimension, role: &Name) -> Result<()> {
        let cols = self.cols.expect("only these have entries");
        let lists = self.scheduler.lists(cols)?;
        let place = lists.place(set);
        let input = self.read(&lists.columns.frame, place, None);
        let through = ScheduledSubscript::Through(FieldRef::new(&input, place));
        self.inputs[0].at.insert(role.clone(), through);
        self.gathered.push(set.clone());
        Ok(())
    }

    fn small(&mut self, field: &Field) -> Result<FieldRef> {
        let columns = self.scheduler.small(field, self.cols)?;
        let field = columns.name(field);
        let input = self.read(&columns.frame, field, None);
        Ok(FieldRef::new(&input, field))
    }

    fn statement(
        self,
        extends: Option<Name>,
        top: Vec<(Name, Target)>,
        outputs: Vec<ScheduledOutput<Expr>>,
    ) -> Result<Scheduled> {
        let listed = self.listed()?;
        Ok(Scheduled::statement(ScheduledStatement {
            extends,
            vars: listed.row.into_iter().chain(listed.col).collect(),
            inputs: listed.inputs,
            top,
            outputs,
        })?)
    }

    /// A statement over the rows and both variables over the columns, that reduces the rows.
    fn with(self, other: Inputs, outputs: Vec<ScheduledOutput<Expr>>) -> Result<Scheduled> {
        let (one, other) = (self.listed()?, other.listed()?);
        Ok(Scheduled::statement(ScheduledStatement {
            extends: None,
            vars: one
                .row
                .into_iter()
                .chain(one.col)
                .chain(other.col)
                .collect(),
            inputs: one.inputs.into_iter().chain(other.inputs).collect(),
            top: vec![],
            outputs,
        })?)
    }

    /// With something that lists the columns, if nothing that is read does: entries that the rows have, or else
    /// a small frame.
    fn listed(mut self) -> Result<Inputs<'s, 'a>> {
        if let (Some((var, _)), Some(cols)) = (&self.col, self.cols) {
            let lists = |input: &ScheduledInput| {
                input
                    .at
                    .values()
                    .any(|at| *at == ScheduledSubscript::Var(var.clone()))
            };
            if !self.inputs.iter().any(lists) {
                let nested = |frame: &Scheduled| {
                    let fields = frame.fields().iter();
                    fields
                        .flat_map(|field| &field.nested)
                        .find_map(|(role, over)| Some((role.clone(), self.at_col(over)?)))
                };
                if let Some((role, at)) = self.rows.and_then(|rows| nested(&rows.frame)) {
                    self.inputs[0].at.insert(role, at);
                } else {
                    let lists = self.scheduler.lists(cols)?.columns.frame;
                    let at = nested(&lists).expect("it has lists over the columns");
                    self.add(&lists, [at].into());
                }
            }
        }
        Ok(self)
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
