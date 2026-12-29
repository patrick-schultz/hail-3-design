//! Reading scheduled frames back from what [`print_scheduled`](super::print_scheduled) writes.
//!
//! What a text cannot say is how the datasets are stored, which a [`StoredFrame`] has. Everything else that
//! decides how a frame is run is in the text. What is there twice, such as how the coordinates of a column
//! are stored, has to be what the constructors find.
//!
//! A subscript has the name of its role if the dimension does not tell which one it is, and is otherwise in the
//! order of the brackets of the frame.
//!
//! Not built yet: the forms that [`scheduled`](super::scheduled) does not have, which are errors that name
//! them.

use std::collections::BTreeMap;

use super::parse::{Arrow, Parser, is_source, measure};
use super::print::{is_ordered, signature};
use super::print_scheduled::{Encoding, SPARSE, STRIPS, encoding, encoding_of, is_repeated};
use super::{
    Cuts, Dimension, FieldType, Frame, FrameError, FrameKind, Lookup, Places, ReadPart, ReadStrips,
    Scheduled, ScheduledAction, ScheduledBody, ScheduledInput, ScheduledKind, ScheduledOutput,
    ScheduledStatement, ScheduledSubscript, Subscript, THIS, Target, Term, Tiles,
};
use crate::expr::{Expr, FieldRef, parse as parse_expr, parse_literal};
use crate::layout::{Layout, Level, Stored};
use crate::text::{Cursor, ParseError};
use crate::types::{HailType, Name, Value, unused_name};

type Result<T> = std::result::Result<T, ParseError>;

/// A frame of a dataset, and what a text does not say of how it is stored.
#[derive(Clone, Debug)]
pub struct StoredFrame {
    pub frame: Frame,
    /// How many coordinates each role has. A continuous dimension has none that are listed.
    pub counts: BTreeMap<Name, usize>,
    /// How it is stored, if it is in strips.
    pub strips: Option<Layout>,
}

impl ScheduledAction {
    /// The action that a text says, which reads some of these stored frames.
    pub fn parse(text: &str, stored: &[StoredFrame]) -> Result<ScheduledAction> {
        let frames = stored.iter().map(|stored| stored.frame.clone()).collect();
        let parser = Text {
            shared: Parser::new(text, frames),
            stored,
            grids: vec![],
        };
        parser.action()
    }
}

const NEEDS_ROLES: &str =
    "this has a dimension twice, so each subscript needs its role, as in `[row: c, col: c2]`";

struct Text<'a> {
    shared: Parser<'a, Scheduled>,
    stored: &'a [StoredFrame],
    grids: Vec<Grids<'a>>,
}

/// `row = (st, r) by blocks(256 per partition)`
#[derive(Clone)]
struct Grids<'a> {
    at: Cursor<'a>,
    flat: Name,
    blocks: Name,
    places: Name,
    by: By,
}

#[derive(Clone, PartialEq)]
enum By {
    /// The strips of a dataset.
    Strips(Name, Option<Name>),
    /// Blocks of this many.
    Every(usize),
    /// Of this many, counted from the start of each partition.
    InPartition(usize),
}

/// What is written of a frame to the left of `=`.
struct Left<'a> {
    at: Cursor<'a>,
    name: Name,
    top: Option<Vec<Slot<'a>>>,
    nested: Vec<Slot<'a>>,
    /// `{+ up = coord}`, or with an arrow.
    index: Option<(Name, Option<Arrow<'a>>)>,
    is_materialized: bool,
}

/// One role of a frame that is made: `[row1]`, `[role: row1]` or `[row1 : kept]`.
#[derive(Clone)]
struct Slot<'a> {
    at: Cursor<'a>,
    role: Option<Name>,
    id: Name,
    /// As it is written.
    encoding: Option<String>,
}

/// A subscript, before it is known what the input that it is of is called.
#[derive(Clone, PartialEq)]
enum At {
    Var(Name),
    Through(FieldRef),
    /// The key of the frame, and what it is.
    Lookup(Vec<Name>, Vec<FieldRef>),
    /// A block and a place in it, which a value can go to.
    Flat([Name; 2]),
}

/// The statement that is being read.
#[derive(Default)]
struct Draft<'a> {
    /// In the order in which they come up. One can be written to before anything is read there.
    vars: Vec<(Name, Option<Dimension>)>,
    inputs: Vec<ScheduledInput>,
    /// The inputs whose whole lists a Lookup searches.
    whole: Vec<Name>,
    top: Option<Vec<At>>,
    outputs: Vec<Line<'a>>,
    /// Each read, and what is after `else`.
    reads: Vec<(Cursor<'a>, FieldRef, Option<Value>)>,
}

/// The lines of one output.
struct Line<'a> {
    at: Cursor<'a>,
    name: Name,
    /// The role, if it is named, and the variable.
    nested: Vec<(Option<Name>, Name)>,
    /// How the places of a list are stored, if it has only some of them.
    sparse: Option<(Cursor<'a>, String)>,
    /// How the places of these variables are numbered, if the line says so.
    numbered: Vec<(Name, String)>,
    /// Whether the first bracket has the names of its roles.
    is_named: bool,
    aggregator: Option<Name>,
    body: ScheduledBody<Expr>,
    arrow: Option<Arrow<'a>>,
    fill: Option<(Cursor<'a>, Value)>,
    /// The variables after `over`.
    over: Vec<Name>,
}

impl<'a> Draft<'a> {
    fn var(&mut self, name: &Name, over: Option<&Dimension>) {
        match self.vars.iter_mut().find(|(var, _)| var == name) {
            // One over the places in blocks can be read where all the points are, and not the other way.
            Some((_, known)) => {
                let is_place = |known: &Dimension| over.is_some_and(|over| over.flat() == known);
                if known.as_ref().is_none_or(is_place) {
                    *known = over.cloned();
                }
            }
            None => self.vars.push((name.clone(), over.cloned())),
        }
    }

    /// What the statement calls an input that is read at these places. It is one that is read there already,
    /// if their other roles are different ones.
    fn input(&mut self, name: &Name, frame: &Scheduled, at: Vec<(Name, At)>) -> Name {
        let subscript = |input: &Name, at: &At| match at {
            At::Var(var) => ScheduledSubscript::Var(var.clone()),
            At::Through(field) => ScheduledSubscript::Through(field.clone()),
            At::Lookup(key, at) => ScheduledSubscript::Lookup(Lookup {
                at: at.clone(),
                key: key.iter().map(|key| FieldRef::new(input, key)).collect(),
            }),
            At::Flat(_) => unreachable!("only what is written has one"),
        };
        let agrees = |input: &&mut ScheduledInput| {
            let is_same = |(role, at): &(Name, At)| {
                let known = input.at.get(role);
                known.is_none_or(|known| *known == subscript(&input.name, at))
            };
            input.frame == *frame && !self.whole.contains(&input.name) && at.iter().all(is_same)
        };
        if let Some(input) = self.inputs.iter_mut().find(agrees) {
            let name = input.name.clone();
            let new = at
                .iter()
                .map(|(role, at)| (role.clone(), subscript(&name, at)));
            input.at.extend(new);
            return name;
        }
        let name = self.unused(name);
        let at = at
            .iter()
            .map(|(role, at)| (role.clone(), subscript(&name, at)));
        self.inputs.push(ScheduledInput {
            name: name.clone(),
            frame: frame.clone(),
            at: at.collect(),
        });
        name
    }

    /// The input that has the whole lists of a frame, for a Lookup to search.
    fn whole(&mut self, name: &Name, frame: &Scheduled) -> Name {
        let mut inputs = self.inputs.iter();
        let is_it =
            |input: &&ScheduledInput| input.frame == *frame && self.whole.contains(&input.name);
        if let Some(input) = inputs.find(is_it) {
            return input.name.clone();
        }
        let name = self.unused(name);
        self.whole.push(name.clone());
        self.inputs.push(ScheduledInput {
            name: name.clone(),
            frame: frame.clone(),
            at: BTreeMap::new(),
        });
        name
    }

    fn unused(&self, name: &Name) -> Name {
        let taken: Vec<&Name> = self.inputs.iter().map(|input| &input.name).collect();
        unused_name(&taken, name)
    }

    fn known_input(&self, name: &Name) -> &ScheduledInput {
        let mut inputs = self.inputs.iter();
        inputs
            .find(|input| input.name == *name)
            .expect("it was added")
    }

    /// The variables that a subscript varies along.
    fn varies(&self, at: &ScheduledSubscript, found: &mut Vec<Name>) {
        let fields = match at {
            ScheduledSubscript::Var(var) => {
                if !found.contains(var) {
                    found.push(var.clone());
                }
                return;
            }
            ScheduledSubscript::Through(field) => std::slice::from_ref(field),
            ScheduledSubscript::Lookup(lookup) => &lookup.at,
        };
        for field in fields {
            let input = self.known_input(&field.input);
            // Those of the field itself, and no other.
            let top = input.frame.top().iter().map(|top| &top.role);
            let field = input.frame.field(&field.field);
            let nested = field.into_iter().flat_map(|field| &field.nested);
            for role in top.chain(nested.map(|(role, _)| role)) {
                if let Some(at) = input.at.get(role) {
                    self.varies(at, found);
                }
            }
        }
    }
}

impl<'a> Text<'a> {
    fn action(mut self) -> Result<ScheduledAction> {
        self.shared.all_given()?;
        self.all_grids()?;
        loop {
            if self.shared.text.word() == "collect" {
                self.shared.text.eat_word("collect");
                let (_, frame) = self.shared.known_frame()?;
                if !self.shared.text.rest().is_empty() {
                    return self.shared.text.expected("the end");
                }
                self.shared.check_given()?;
                let unread = |grid: &&Grids| !self.shared.is_known(&grid.places);
                if let Some(grid) = self.grids.iter().find(unread) {
                    let problem = format!("no frame has the blocks {}", grid.blocks);
                    return grid.at.error(problem);
                }
                return Ok(ScheduledAction::Collect(frame));
            }
            self.frame()?;
        }
    }

    /// How dimensions are cut into blocks.
    fn all_grids(&mut self) -> Result<()> {
        let text = &mut self.shared.text;
        if text.word() != "grids" || !text.is_name_before(":") {
            return Ok(());
        }
        text.eat_word("grids");
        text.expect(":")?;
        loop {
            // A frame has no name in brackets after its `=`.
            let at = self.shared.text;
            let mut ahead = at;
            if ahead.name().is_err() || !ahead.eat("=") || !ahead.eat("(") {
                return Ok(());
            }
            let text = &mut self.shared.text;
            let flat = text.name()?;
            text.expect("=")?;
            text.expect("(")?;
            let blocks = text.name()?;
            text.expect(",")?;
            let places = text.name()?;
            text.expect(")")?;
            if !text.eat_word("by") {
                return text.expected("`by`");
            }
            let mut after = *text;
            let is_made = after.eat_word("blocks") && after.next_is("(");
            let by = if is_made {
                *text = after;
                text.expect("(")?;
                let size = number(text)?;
                let in_partition = text.eat_word("per");
                if in_partition && !text.eat_word("partition") {
                    return text.expected("`partition`");
                }
                text.expect(")")?;
                match in_partition {
                    true => By::InPartition(size),
                    false => By::Every(size),
                }
            } else {
                let (path, version) = self.shared.source()?;
                self.shared.text.expect(".")?;
                if !self.shared.text.eat_word(STRIPS) {
                    return self.shared.text.expected("`strips`");
                }
                By::Strips(path, version)
            };
            let mut others = self.grids.iter();
            if places == blocks || others.any(|other| other.places == places) {
                return at.error(format!("{places} is the name of two dimensions"));
            }
            self.grids.push(Grids {
                at,
                flat,
                blocks,
                places,
                by,
            });
        }
    }

    /// The grid that has these places in its blocks.
    fn grid_of(&self, places: &Name) -> Option<&Grids<'a>> {
        self.grids.iter().find(|grid| grid.places == *places)
    }

    /// Let the names of a grid be those of the dimension of some places, whose `flat` one is known.
    fn bind_places(&mut self, at: Cursor, id: &Name, places: &Dimension) -> Result<()> {
        let Some(grid) = self.grid_of(id).cloned() else {
            return at.error(format!(
                "{id} has places in blocks, and is not under `grids:`"
            ));
        };
        let cut = self.shared.dimension(grid.at, &grid.flat)?;
        if cut.dimension != *places.flat() {
            return at.error(format!("{} is not what is cut here", grid.flat));
        }
        self.shared.bind(at, id, places.clone(), (0, 0))?;
        let blocks = places.grid().expect("they are places").blocks().clone();
        self.shared.bind(grid.at, &grid.blocks, blocks, (0, 0))
    }

    fn left(&mut self) -> Result<Left<'a>> {
        let is_materialized = self.shared.text.eat("@materialize");
        if self.shared.text.next_is("@") {
            return self.shared.text.expected("`@materialize`");
        }
        let at = self.shared.text;
        let name = self.shared.text.name()?;
        if self.shared.frames.contains_key(&name) {
            return at.error(format!("the frame {name} is there twice"));
        }
        let top = match self.shared.text.eat("[") {
            true => Some(self.slots()?),
            false => None,
        };
        let nested = match top.is_some() && self.shared.text.eat("[") {
            true => self.slots()?,
            false => vec![],
        };
        let mut index = None;
        if self.shared.text.eat("{") {
            // The one field of `numbers`, or one more than the given frame has.
            let is_added = self.shared.text.eat("+");
            let name = self.shared.text.name()?;
            let mut arrow = None;
            if is_added && self.shared.text.eat(":") {
                arrow = Some(self.shared.arrow()?);
            } else if is_added {
                self.shared.text.expect("=")?;
                if !self.shared.text.eat_word("coord") {
                    return self.shared.text.expected("`coord`");
                }
            }
            self.shared.text.expect("}")?;
            index = Some((name, arrow));
        }
        Ok(Left {
            at,
            name,
            top,
            nested,
            index,
            is_materialized,
        })
    }

    /// The rest of a bracket of a frame that is made.
    fn slots(&mut self) -> Result<Vec<Slot<'a>>> {
        let mut slots = Vec::new();
        while !self.shared.text.eat("]") {
            if !slots.is_empty() {
                self.shared.text.expect(",")?;
            }
            let at = self.shared.text;
            let mut slot = Slot {
                at,
                role: None,
                id: self.shared.text.name()?,
                encoding: None,
            };
            let is_place = self.grid_of(&slot.id).is_some();
            if self.shared.text.eat(":") {
                slot.encoding = self.encoding()?;
                if slot.encoding.is_none() && is_place {
                    slot.encoding = Some(self.shared.text.name()?.to_string());
                } else if slot.encoding.is_none() {
                    slot.role = Some(slot.id);
                    slot.id = self.shared.text.name()?;
                    if self.shared.text.eat(":") {
                        slot.encoding = match self.encoding()? {
                            Some(encoding) => Some(encoding),
                            None => Some(self.shared.text.name()?.to_string()),
                        };
                    }
                }
            }
            slots.push(slot);
        }
        Ok(slots)
    }

    /// How coordinates are stored, where something says it.
    fn stored_as(&mut self) -> Result<String> {
        match self.encoding()? {
            Some(encoding) => Ok(encoding),
            None => Ok(self.shared.text.name()?.to_string()),
        }
    }

    /// How coordinates are stored, unless a name is next.
    fn encoding(&mut self) -> Result<Option<String>> {
        for word in ["kept", "run"] {
            if self.shared.text.eat_word(word) {
                return Ok(Some(word.into()));
            }
        }
        Ok(self.shared.kind()?.map(|kind| signature(&kind)))
    }

    fn frame(&mut self) -> Result<()> {
        let left = self.left()?;
        self.shared.text.expect("=")?;
        let word = self.shared.text.word();
        let mut after = self.shared.text;
        after.eat_word(word);
        let mut frame = match word {
            "read" => {
                self.shared.text = after;
                self.read(&left)?
            }
            "filter" | "sort" | "numbers" | "points" if after.eat("(") => {
                self.shared.text = after;
                match word {
                    "filter" => self.filter(&left)?,
                    "sort" => self.sort(&left)?,
                    "points" => self.points(&left)?,
                    _ => self.numbers(&left)?,
                }
            }
            "group" | "lookup" | "join" | "unnest" | "concat" | "range" if after.next_is("(") => {
                let problem = format!("{word} is a line of a scheduled frame, or is not built yet");
                return self.shared.text.error(problem);
            }
            _ if self.are_tiles(&left) => self.tiles(&left)?,
            _ => {
                let has_index = left.index.is_some();
                if has_index {
                    let problem = format!("{} says which fields it has after `=`", left.name);
                    return left.at.error(problem);
                }
                self.statement(&left)?
            }
        };
        if self.shared.text.word() == "in" {
            self.shared.text.eat_word("in");
            let at = self.shared.text;
            let tasks = number(&mut self.shared.text)?;
            if !self.shared.text.eat_word("tasks") && !self.shared.text.eat_word("task") {
                return self.shared.text.expected("`tasks`");
            }
            if tasks == 0 {
                return at.error("there has to be a task");
            }
            frame = frame.in_tasks(tasks);
        }
        if left.is_materialized {
            frame = frame.materialize();
        }
        self.shared.frames.insert(left.name, frame);
        Ok(())
    }

    /// Whether the header has what a frame has.
    fn check_header(&self, left: &Left<'a>, frame: &Scheduled) -> Result<()> {
        let slots = left.top.as_deref().unwrap_or_default();
        if slots.len() != frame.top().len() {
            let count = frame.top().len();
            return left.at.error(format!(
                "{} has {count} columns that tell its rows apart",
                left.name
            ));
        }
        for (slot, top) in slots.iter().zip(frame.top()) {
            let stored = encoding(frame, top);
            self.check_slot(&left.name, slot, (&top.role, &top.dimension), stored)?;
        }
        Ok(())
    }

    /// Whether a variable of a frame, or of one of its fields, is written as what it is.
    fn check_slot(
        &self,
        name: &Name,
        slot: &Slot<'a>,
        (role, over): (&Name, &Dimension),
        stored: Option<Encoding>,
    ) -> Result<()> {
        let known = &self.shared.dimension(slot.at, &slot.id)?.dimension;
        if known != over || slot.role.as_ref().unwrap_or(known.label()) != role {
            let problem = format!("{name} is not over {} here", slot.id);
            return slot.at.error(problem);
        }
        let expected = match stored {
            None => None,
            Some(Encoding::Kept) => Some("kept".into()),
            Some(Encoding::Run) => Some("run".into()),
            Some(Encoding::Key(key)) => Some(key),
            Some(Encoding::Flat(flat)) => {
                let grid = self.grid_of(&slot.id).map(|grid| &grid.flat);
                debug_assert!(over.flat() == flat);
                grid.map(ToString::to_string)
            }
        };
        if expected != slot.encoding {
            let is = expected.map_or("numbered from 0".into(), |is| format!("stored as `{is}`"));
            return slot.at.error(format!("{} is {is}", slot.id));
        }
        Ok(())
    }

    /// The only slot of a header, which has a dimension that is made here.
    fn bind_made(&mut self, left: &Left<'a>, frame: &Scheduled) -> Result<()> {
        let (Some([slot]), [top]) = (left.top.as_deref(), frame.top()) else {
            return left
                .at
                .error(format!("{} is over one dimension", left.name));
        };
        if self.shared.is_known(&slot.id) {
            let problem = format!(
                "a new dimension is made here, and {} is an old one",
                slot.id
            );
            return slot.at.error(problem);
        }
        self.shared
            .bind(slot.at, &slot.id, top.dimension.clone(), (0, 0))?;
        self.check_header(left, frame)
    }

    /// The index field that a constructor adds.
    fn added(&self, left: &Left<'a>) -> Result<Name> {
        match &left.index {
            Some((name, _)) => Ok(name.clone()),
            None => left.at.error(format!(
                "{} has one field more, as in {{+ up = coord}}",
                left.name
            )),
        }
    }

    fn filter(&mut self, left: &Left<'a>) -> Result<Scheduled> {
        let (_, of) = self.shared.known_frame()?;
        self.shared.text.expect(",")?;
        let mut field = |_: &mut Cursor<'a>, name: Name| Ok(Expr::field(THIS, &name));
        let keep = parse_expr(&mut self.shared.text, &mut field)?;
        self.shared.text.expect(")")?;
        let index = self.added(left)?;
        if let Some((_, Some(arrow))) = &left.index {
            return arrow
                .at
                .error("a filter does not store the old coordinates: `= coord`");
        }
        let frame = of
            .filter(&keep, &index)
            .map_err(|error| wrong(left, &error))?;
        self.bind_made(left, &frame)?;
        Ok(frame)
    }

    fn sort(&mut self, left: &Left<'a>) -> Result<Scheduled> {
        let (_, of) = self.shared.known_frame()?;
        let by = match self.shared.text.eat(")") {
            true => vec![],
            false => {
                self.shared.text.expect(",")?;
                self.shared.names(")")?
            }
        };
        let index = self.added(left)?;
        let frame = of.sort(&by, &index).map_err(|error| wrong(left, &error))?;
        self.bind_made(left, &frame)?;
        match (&left.index, frame.field(&index).map(|field| &field.ty)) {
            (Some((_, Some(arrow))), Some(FieldType::Index(ty))) => {
                self.shared.check_arrow(arrow, &index, ty)?;
            }
            _ => {
                return left
                    .at
                    .error(format!("{index} is a column, so it has an arrow"));
            }
        }
        Ok(frame)
    }

    /// `Genome [genome] {locus} = points(genome)`
    fn points(&mut self, left: &Left<'a>) -> Result<Scheduled> {
        let at = self.shared.text;
        let id = self.shared.text.name()?;
        self.shared.text.expect(")")?;
        let genome = self.shared.dimension(at, &id)?.dimension.clone();
        if genome.domain().is_none() || genome.grid().is_some() {
            return at.error(format!("{id} is not continuous"));
        }
        let frame = Scheduled::points(&genome).map_err(|error| wrong(left, &error))?;
        let key = &frame.fields()[0].name;
        match (left.top.as_deref(), &left.index) {
            (Some([slot]), Some((name, None))) if slot.id == id && name == key => Ok(frame),
            _ => {
                let problem = format!("this is {} [{id}] {{{key}}}", left.name);
                left.at.error(problem)
            }
        }
    }

    /// `B [cb] {i} = numbers(cb)`
    fn numbers(&mut self, left: &Left<'a>) -> Result<Scheduled> {
        let at = self.shared.text;
        let id = self.shared.text.name()?;
        self.shared.text.expect(")")?;
        let blocks = self.shared.dimension(at, &id)?.dimension.clone();
        let grids = self.grids.iter().filter(|grid| grid.blocks == id);
        let places = grids.filter_map(|grid| self.shared.dimension(at, &grid.places).ok());
        let places = places.map(|places| places.dimension.clone()).next();
        let Some(places) = places else {
            return at.error(format!("{id} has no blocks"));
        };
        let grid = places.grid().expect("it is under `grids:`");
        let frame = Scheduled::blocks(grid).map_err(|error| wrong(left, &error))?;
        let is_it = match (left.top.as_deref(), &left.index) {
            (Some([slot]), Some((name, None))) => {
                slot.id == id && *name == frame.fields()[0].name && *grid.blocks() == blocks
            }
            _ => false,
        };
        match is_it {
            true => Ok(frame),
            false => left.at.error(format!("this is {} [{id}] {{i}}", left.name)),
        }
    }

    fn read(&mut self, left: &Left<'a>) -> Result<Scheduled> {
        let at = self.shared.text;
        let stored = self.stored()?;
        self.shared.text.expect("{")?;
        // The parts of a row have brackets after them.
        let start = self.shared.text;
        let frame = match self.shared.names("}") {
            Ok(fields) if self.shared.text.next_is("[") => self.read_parts(left, stored, fields)?,
            _ => {
                self.shared.text = start;
                self.read_strips(left, at, stored)?
            }
        };
        self.check_header(left, &frame)?;
        Ok(frame)
    }

    fn stored(&mut self) -> Result<StoredFrame> {
        let frame = self.shared.stored_frame()?;
        let mut stored = self.stored.iter();
        let stored = stored.find(|stored| stored.frame == frame);
        Ok(stored.expect("it was found among them").clone())
    }

    fn read_parts(
        &mut self,
        left: &Left<'a>,
        first: StoredFrame,
        fields: Vec<Name>,
    ) -> Result<Scheduled> {
        let slots = left.top.clone().unwrap_or_default();
        let mut top: Vec<Name> = Vec::new();
        for slot in &slots {
            let role = slot.role.as_ref();
            let (role, over) = self
                .shared
                .stored_role(slot.at, &first.frame, role, &slot.id)?;
            self.shared.bind_given(slot.at, &slot.id, &over)?;
            top.push(role);
        }
        let mut parts = Vec::new();
        let (mut stored, mut fields) = (first, fields);
        loop {
            let nested = self.part(&stored, &slots)?;
            parts.push(ReadPart {
                frame: stored.frame.clone(),
                fields,
                nested,
            });
            if !self.shared.text.eat(",") {
                break;
            }
            stored = self.stored()?;
            self.shared.text.expect("{")?;
            fields = self.shared.names("}")?;
        }
        let top: Vec<&str> = top.iter().map(|role| &**role).collect();
        let read = Scheduled::read(&top, parts).map_err(|error| wrong(left, &error))?;
        let at = self.shared.text;
        if !self.shared.text.eat_word("cut") {
            return Ok(read);
        }
        self.word("by")?;
        let mut by = vec![self.shared.text.name()?];
        while self.shared.text.eat(",") {
            by.push(self.shared.text.name()?);
        }
        let types = by
            .iter()
            .map(|name| read.field(name)?.value_type().cloned());
        let Some(types) = types.collect::<Option<Vec<_>>>() else {
            return at.error(format!("{} has no such key", left.name));
        };
        self.word("at")?;
        self.shared.text.expect("[")?;
        let mut cuts = Vec::new();
        while !self.shared.text.eat("]") {
            if !cuts.is_empty() {
                self.shared.text.expect(",")?;
            }
            cuts.push(self.key(&types)?);
        }
        let cuts = Cuts { by, at: cuts };
        read.cut(cuts)
            .or_else(|error| at.error(format!("{}: {error}", left.name)))
    }

    /// The brackets of one part of a row that is read: `[row]`, `[row][col]` or `[row][C.up[][col1]]`.
    fn part(&mut self, stored: &StoredFrame, slots: &[Slot<'a>]) -> Result<Vec<(Name, Places)>> {
        self.shared.text.expect("[")?;
        for (i, slot) in slots.iter().enumerate() {
            if i > 0 {
                self.shared.text.expect(",")?;
            }
            if !self.shared.text.eat_word(&slot.id) {
                return self.shared.text.expected(&format!("`{}`", slot.id));
            }
        }
        self.shared.text.expect("]")?;
        let mut nested = Vec::new();
        if !self.shared.text.eat("[") {
            return Ok(nested);
        }
        while !self.shared.text.eat("]") {
            if !nested.is_empty() {
                self.shared.text.expect(",")?;
            }
            let at = self.shared.text;
            let count = |role: &Name| match stored.counts.get(role) {
                Some(count) => Ok(*count),
                None => at.error(format!("{role} is not stored in lists")),
            };
            if !self.shared.text.is_name_before(".") {
                let id = self.shared.text.name()?;
                let (role, over) = self.shared.stored_role(at, &stored.frame, None, &id)?;
                self.shared.bind_given(at, &id, &over)?;
                nested.push((role.clone(), Places::Every(count(&role)?)));
                continue;
            }
            let (name, frame) = self.shared.known_frame()?;
            self.shared.text.expect(".")?;
            let field = self.shared.text.name()?;
            let Some(FieldType::Index(ty)) = frame.field(&field).map(|field| &field.ty) else {
                return at.error(format!("{name} has no index field {field}"));
            };
            let mut roles = stored.frame.roles().iter();
            let Some((role, _)) = roles.find(|(_, over)| **over == ty.into) else {
                return at.error(format!("{field} does not point into what is stored"));
            };
            let over: Vec<_> = frame
                .field(&field)
                .iter()
                .flat_map(|field| &field.nested)
                .collect();
            self.shared.text.expect("[")?;
            self.shared.text.expect("]")?;
            self.shared.text.expect("[")?;
            let place = self.shared.text;
            let id = self.shared.text.name()?;
            self.shared.text.expect("]")?;
            let known = &self.shared.dimension(place, &id)?.dimension;
            if !matches!(over[..], [(_, over)] if over == known) {
                return place.error(format!("{field} is not over {id}"));
            }
            let places = Places::At {
                field,
                of: count(role)?,
                frame,
            };
            nested.push((role.clone(), places));
        }
        Ok(nested)
    }

    fn word(&mut self, word: &str) -> Result<()> {
        match self.shared.text.eat_word(word) {
            true => Ok(()),
            false => self.shared.text.expected(&format!("`{word}`")),
        }
    }

    /// A value for each field of a key: `10`, or `(10, 'A')`.
    fn key(&mut self, types: &[HailType]) -> Result<Vec<Value>> {
        let is_tuple = types.len() != 1;
        if is_tuple {
            self.shared.text.expect("(")?;
        }
        let mut values = Vec::new();
        for (i, ty) in types.iter().enumerate() {
            if i > 0 {
                self.shared.text.expect(",")?;
            }
            values.push(self.literal(ty)?);
        }
        if is_tuple {
            self.shared.text.expect(")")?;
        }
        Ok(values)
    }

    /// A literal of a type.
    fn literal(&mut self, ty: &HailType) -> Result<Value> {
        let at = self.shared.text;
        let (found, value) = parse_literal(&mut self.shared.text)?;
        match found == *ty {
            true => Ok(value),
            false => at.error(format!("this is a value of type {found}, and not {ty}")),
        }
    }

    /// `NA` alone, or a literal.
    fn fill(&mut self, ty: &HailType) -> Result<Value> {
        let mut after = self.shared.text;
        if after.eat_word("NA") && !after.next_is(":") {
            self.shared.text = after;
            return Ok(Value::NA);
        }
        self.literal(ty)
    }

    /// `{DP[sparse v : row] fill NA, present[sparse v : row] = True fill False}  cut by st at [3, 6]`
    fn read_strips(
        &mut self,
        left: &Left<'a>,
        at: Cursor<'a>,
        stored: StoredFrame,
    ) -> Result<Scheduled> {
        let Some(layout) = stored.strips.clone() else {
            let problem = "this is not stored in strips, so it needs brackets after its fields";
            return at.error(problem);
        };
        let mut fields = Vec::new();
        let mut nested: Vec<Vec<Slot<'a>>> = Vec::new();
        while !self.shared.text.eat("}") {
            if !fields.is_empty() {
                self.shared.text.expect(",")?;
            }
            let at = self.shared.text;
            let name = self.shared.text.name()?;
            let Some(field) = layout.fields.iter().find(|field| field.name == name) else {
                return at.error(format!("no field {name} is stored"));
            };
            nested.push(vec![]);
            if let [(_, level), ..] = &field.nested[..] {
                self.shared.text.expect("[")?;
                if let Level::Sparse(_) = level {
                    self.word(SPARSE)?;
                }
                nested.pop();
                nested.push(self.slots()?);
            }
            let mut constant = None;
            if self.shared.text.eat("=") {
                constant = Some(self.literal(&field.value)?);
            }
            let mut fill = None;
            if self.shared.text.eat_word("fill") {
                fill = Some(self.fill(&field.value)?);
            }
            let known = match &field.stored {
                Stored::Constant(value) => Some(value),
                _ => None,
            };
            let is_same = |a: Option<&Value>, b: Option<&Value>| {
                let written = |value: &Value| super::print_scheduled::literal(&field.value, value);
                a.map(written) == b.map(written)
            };
            if !is_same(constant.as_ref(), known) || !is_same(fill.as_ref(), field.fill.as_ref()) {
                return at.error(format!("{name} is stored with another value or `fill`"));
            }
            fields.push(name);
        }
        if left.index.is_some() {
            return left
                .at
                .error("a read of strips has the fields that are stored");
        }
        let FrameKind::Read { source, .. } = stored.frame.kind() else {
            unreachable!("only a read is stored");
        };
        let source = source.clone();
        let slots = left.top.clone().unwrap_or_default();
        let mut cuts = Vec::new();
        if self.shared.text.eat_word("cut") {
            self.word("by")?;
            let at = self.shared.text;
            let id = self.shared.text.name()?;
            if slots.first().is_none_or(|slot| slot.id != id) {
                return at.error("a read of strips is cut by its first dimension");
            }
            self.word("at")?;
            self.shared.text.expect("[")?;
            while !self.shared.text.eat("]") {
                if !cuts.is_empty() {
                    self.shared.text.expect(",")?;
                }
                let at = self.shared.text;
                let cut = number(&mut self.shared.text)?;
                if cuts.last().is_some_and(|last| *last >= cut) {
                    return at.error("the first strips of the partitions rise");
                }
                cuts.push(cut);
            }
        }
        let read = ReadStrips {
            frame: stored.frame,
            fields,
            layout,
            counts: stored.counts,
            cuts,
        };
        let frame = Scheduled::strips(read).map_err(|error| wrong(left, &error))?;
        if slots.len() != frame.top().len() {
            return left
                .at
                .error(format!("{} has other columns: {frame}", left.name));
        }
        // Those of the frame, and then those of each field.
        let of_top = frame.top().iter().map(|top| &top.dimension);
        let mut every: Vec<(&Slot, &Dimension)> = slots.iter().zip(of_top).collect();
        for (slots, field) in nested.iter().zip(frame.fields()) {
            if slots.len() != field.nested.len() {
                let count = field.nested.len();
                return left.at.error(format!("{} is in {count} lists", field.name));
            }
            every.extend(slots.iter().zip(field.nested.iter().map(|(_, over)| over)));
        }
        for (slot, over) in &every {
            if over.grid().is_none() {
                continue;
            }
            let Some(grid) = self.grid_of(&slot.id).cloned() else {
                let problem = format!(
                    "{} has places in strips, and is not under `grids:`",
                    slot.id
                );
                return slot.at.error(problem);
            };
            let is_there = matches!(&grid.by, By::Strips(path, version)
                if is_source(&source, path, version.as_ref()));
            if !is_there || slots[0].id != grid.blocks {
                return grid
                    .at
                    .error(format!("{} is not cut by this in {}", grid.flat, left.name));
            }
            self.shared.bind_given(grid.at, &grid.flat, over.flat())?;
            self.bind_places(slot.at, &slot.id, over)?;
        }
        for (i, (slot, over)) in every.into_iter().enumerate() {
            if over.grid().is_some() {
                continue;
            }
            match i {
                0 => self.shared.bind(slot.at, &slot.id, over.clone(), (0, 0))?,
                _ => self.shared.bind_given(slot.at, &slot.id, over)?,
            }
        }
        for (slots, field) in nested.iter().zip(frame.fields()) {
            for (slot, (role, over)) in slots.iter().zip(&field.nested) {
                let stored = frame.sparse(role);
                let stored = stored.and_then(|coord| encoding_of(coord, over));
                self.check_slot(&field.name, slot, (role, over), stored)?;
            }
        }
        Ok(frame)
    }

    /// Whether the header has two kinds of blocks that are made here.
    fn are_tiles(&self, left: &Left<'a>) -> bool {
        let Some([strips, blocks]) = left.top.as_deref() else {
            return false;
        };
        let is_new = |slot: &Slot| {
            let mut grids = self.grids.iter();
            let is_made =
                |grid: &Grids| grid.blocks == slot.id && !matches!(grid.by, By::Strips(..));
            grids.any(is_made) && !self.shared.is_known(&slot.id)
        };
        is_new(strips) && is_new(blocks)
    }

    /// `Z [st, cb] = { z[st, cb][r, c] = F.z[(st, r)][(cb, c)] }`
    fn tiles(&mut self, left: &Left<'a>) -> Result<Scheduled> {
        let slots = left.top.as_deref().expect("it was looked at");
        if !left.is_materialized {
            return left
                .at
                .error("tiles are stored before they are read: `@materialize`");
        }
        let mut of: Option<(Name, Scheduled)> = None;
        let mut fields = Vec::new();
        let mut places: Option<[Name; 2]> = None;
        self.shared.text.expect("{")?;
        while !self.shared.text.eat("}") {
            let at = self.shared.text;
            let name = self.shared.text.name()?;
            let [strips, blocks] = [0, 1].map(|i| slots[i].id.clone());
            self.pair("[", "]", &[Some(&strips), Some(&blocks)])?;
            let known = places.clone();
            let known = known.as_ref().map(|[row, col]| [Some(row), Some(col)]);
            let found = self.pair("[", "]", &known.unwrap_or([None, None]))?;
            self.shared.text.expect("=")?;
            let (from, frame) = self.shared.known_frame()?;
            self.shared.text.expect(".")?;
            let field = self.shared.text.name()?;
            for (block, place) in [&strips, &blocks].into_iter().zip(&found) {
                self.shared.text.expect("[")?;
                self.pair("(", ")", &[Some(block), Some(place)])?;
                self.shared.text.expect("]")?;
            }
            if field != name || of.as_ref().is_some_and(|(first, _)| *first != from) {
                return at.error("the tiles of a frame are of some fields of one other");
            }
            of = Some((from, frame));
            places = Some(found);
            fields.push(name);
        }
        let (Some((_, of)), Some(places)) = (of, places) else {
            return left.at.error(format!("{} has no line", left.name));
        };
        let mut sizes = [0, 0];
        for (i, (slot, places)) in slots.iter().zip(&places).enumerate() {
            let grid = self.grid_of(places).filter(|grid| grid.blocks == slot.id);
            sizes[i] = match (i, grid.map(|grid| &grid.by)) {
                (0, Some(By::InPartition(size))) | (1, Some(By::Every(size))) => *size,
                (0, _) => {
                    let problem = "the rows of a tile are cut by `blocks(… per partition)`";
                    return slot.at.error(problem);
                }
                _ => {
                    return slot
                        .at
                        .error("the columns of a tile are cut by `blocks(…)`");
                }
            };
        }
        let [rows, cols] = sizes;
        let roles = slots.iter().map(|slot| match &slot.role {
            Some(role) => role.clone(),
            None => self.shared.label(&slot.id).into(),
        });
        let roles: Vec<Name> = roles.collect();
        let tiles = Tiles {
            of,
            fields,
            rows,
            cols,
        };
        let frame = Scheduled::tiles(tiles, [&roles[0], &roles[1]]);
        let frame = frame.map_err(|error| wrong(left, &error))?;
        let nested = frame.fields()[0].nested.iter();
        for (id, (_, over)) in places.iter().zip(nested) {
            self.bind_places(left.at, id, over)?;
        }
        self.check_header(left, &frame)?;
        Ok(frame)
    }

    /// Two names, which are these if it is known.
    fn pair(&mut self, open: &str, close: &str, known: &[Option<&Name>; 2]) -> Result<[Name; 2]> {
        self.shared.text.expect(open)?;
        let mut names = Vec::new();
        for (i, known) in known.iter().enumerate() {
            if i > 0 {
                self.shared.text.expect(",")?;
            }
            let at = self.shared.text;
            let name = self.shared.text.name()?;
            if known.is_some_and(|known| *known != name) {
                return at.error("the blocks and the places of tiles are the same on each side");
            }
            names.push(name);
        }
        self.shared.text.expect(close)?;
        let mut names = names.into_iter();
        Ok([0, 1].map(|_| names.next().expect("there are two")))
    }

    /// `{ … }`, `F + { … }`, `F.{a, b}[r][c]`, or the last with `+ { … }` after it.
    fn statement(&mut self, left: &Left<'a>) -> Result<Scheduled> {
        let mut draft = Draft::default();
        let mut extends = None;
        let mut has_lines = true;
        // The roles of the first bracket, and the dimensions of those that are not new.
        let mut roles: Vec<(Option<Name>, Option<Dimension>)> = Vec::new();
        for slot in left.top.iter().flatten().chain(&left.nested) {
            let mut over = None;
            if self.shared.is_known(&slot.id) {
                over = Some(self.shared.dimension(slot.at, &slot.id)?.dimension.clone());
            }
            let label = over.as_ref().map(|over| over.label().clone());
            roles.push((slot.role.clone().or(label), over));
        }
        let nested = roles.split_off(left.top.as_ref().map_or(0, Vec::len));
        if !self.shared.text.next_is("{") {
            let at = self.shared.text;
            let (name, base) = self.shared.known_frame()?;
            if self.shared.text.eat(".") {
                self.copies(left, &mut draft, (&name, &base), [&roles, &nested])?;
                has_lines = self.shared.text.eat("+");
            } else {
                self.shared.text.expect("+")?;
                if left.top.is_some() {
                    let problem = format!(
                        "{} has the rows of {name}, so it has no brackets",
                        left.name
                    );
                    return left.at.error(problem);
                }
                let top = base.top().iter();
                roles = top
                    .map(|top| (Some(top.role.clone()), Some(top.dimension.clone())))
                    .collect();
                extends = Some((at, name, base));
            }
        } else if !left.nested.is_empty() {
            return left.at.error(format!(
                "each line of {} has its own second bracket",
                left.name
            ));
        } else if left.top.is_none() {
            return left
                .at
                .error(format!("{} needs its first bracket here", left.name));
        }
        let mut base = None;
        if has_lines {
            self.shared.text.expect("{")?;
            // The rows that it extends are those that the first line writes to.
            if let Some((at, name, frame)) = &extends {
                let mut ahead = self.shared.text;
                if !ahead.next_is("[") {
                    ahead.name()?;
                }
                let start = std::mem::replace(&mut self.shared.text, ahead);
                let (top, _) = self.places(&mut draft, &roles)?;
                self.shared.text = start;
                let read = frame
                    .top()
                    .iter()
                    .map(|top| top.role.clone())
                    .zip(top.clone());
                if top.iter().any(|at| !matches!(at, At::Var(_))) {
                    return at.error(format!("{} has the rows of {name}", left.name));
                }
                base = Some(draft.input(name, frame, read.collect()));
            }
            while !self.shared.text.eat("}") {
                self.line(&mut draft, &roles)?;
            }
        }
        let mut boxes = None;
        if self.shared.text.eat_word("boxes") {
            let at = self.shared.text;
            self.shared.text.expect("(")?;
            let mut sizes = Vec::new();
            while !self.shared.text.eat(")") {
                if !sizes.is_empty() {
                    self.shared.text.expect(",")?;
                }
                let var = self.shared.text.name()?;
                self.shared.text.expect(":")?;
                sizes.push((var, number(&mut self.shared.text)?));
            }
            boxes = Some((at, sizes));
        }

        let lines = std::mem::take(&mut draft.outputs);
        let mut frame = self.built(left, draft, &lines, &roles, base)?;
        if extends.is_none() {
            for (slot, top) in left.top.iter().flatten().zip(frame.top()) {
                if !self.shared.is_known(&slot.id) {
                    self.shared
                        .bind(slot.at, &slot.id, top.dimension.clone(), (0, 0))?;
                }
            }
            self.check_header(left, &frame)?;
        }
        for line in &lines {
            let is_named = line.is_named && line.nested.iter().all(|(role, _)| role.is_some());
            if !is_named && is_repeated(&frame, Some(&line.name)) {
                return line.at.error(NEEDS_ROLES);
            }
            let field = frame.field(&line.name).map(|field| &field.ty);
            match (&line.arrow, field) {
                (Some(arrow), Some(FieldType::Index(ty))) => {
                    self.shared.check_arrow(arrow, &line.name, ty)?;
                }
                (Some(arrow), _) => {
                    return arrow
                        .at
                        .error(format!("{} is not an index field", line.name));
                }
                (None, _) => {}
            }
        }
        if let Some(first) = lines.iter().find(|line| line.fill.is_some())
            && lines.iter().all(|line| frame.fill(&line.name).is_none())
        {
            let (at, _) = first.fill.as_ref().expect("it was found");
            frame = frame
                .leave_out()
                .or_else(|error| at.error(error.to_string()))?;
        }
        for line in &lines {
            self.check_missing(&frame, line)?;
        }
        // How a role is numbered is said once.
        let mut told: Vec<Name> = Vec::new();
        for (slot, (role, over)) in left.nested.iter().zip(&nested) {
            let (Some(role), Some(over)) = (role, over) else {
                continue;
            };
            let numbered = frame.numbered(role);
            let numbered = numbered.and_then(|coord| encoding_of(coord, over));
            self.check_slot(&left.name, slot, (role, over), numbered)?;
            told.push(role.clone());
        }
        if let Some((_, _, base)) = &extends {
            told.extend(base.numbered_roles().cloned());
        }
        for line in &lines {
            self.check_numbered(&frame, line, &told)?;
        }
        if let Some((at, sizes)) = boxes {
            frame = frame
                .in_boxes(&sizes)
                .or_else(|error| at.error(error.to_string()))?;
        }
        Ok(frame)
    }

    /// How a line says that places are numbered follows from what the statement reads.
    fn check_numbered(&self, frame: &Scheduled, line: &Line<'a>, told: &[Name]) -> Result<()> {
        // The variables of the line are those of the header, if it has the brackets.
        let field = frame.field(&line.name).expect("each line is a field");
        for ((role, over), (_, var)) in field.nested.iter().zip(&line.nested) {
            let numbered = frame.numbered(role).filter(|_| !told.contains(role));
            let id = match numbered.and_then(|coord| encoding_of(coord, over)) {
                Some(Encoding::Flat(flat)) => self.shared.id_of(flat).map(ToString::to_string),
                _ => None,
            };
            let said = line.numbered.iter().find(|(other, _)| other == var);
            if said.map(|(_, said)| said) != id.as_ref() {
                return line.at.error(match id {
                    Some(id) => format!("the places of {var} are numbered as `{var} : {id}`"),
                    None if frame.numbered(role).is_some() => {
                        format!("how {var} is numbered is said before this line")
                    }
                    None => format!("the places of {var} are numbered from 0"),
                });
            }
        }
        Ok(())
    }

    /// What a line says of where nothing is stored follows from what the statement reads.
    fn check_missing(&self, frame: &Scheduled, line: &Line<'a>) -> Result<()> {
        let field = frame.field(&line.name).expect("each line is a field");
        let mut nested = field.nested.iter();
        let sparse = nested.find_map(|(role, over)| encoding_of(frame.sparse(role)?, over));
        let sparse = sparse.map(|sparse| match sparse {
            Encoding::Kept => "kept".into(),
            Encoding::Run => "run".into(),
            Encoding::Key(key) => key,
            Encoding::Flat(flat) => match self.shared.id_of(flat) {
                Some(id) => id.to_string(),
                None => flat.label().to_string(),
            },
        });
        if line.sparse.as_ref().map(|(_, said)| said) != sparse.as_ref() {
            let at = line.sparse.as_ref().map_or(line.at, |(at, _)| *at);
            return at.error(match sparse {
                Some(sparse) => {
                    format!("{} is in lists that are `{SPARSE} … : {sparse}`", line.name)
                }
                None => format!("{} has every place", line.name),
            });
        }
        let found = frame.fill(&line.name);
        if line.fill.as_ref().map(|(_, value)| value) != found {
            let at = line.fill.as_ref().map_or(line.at, |(at, _)| *at);
            return at.error(match (found, field.value_type()) {
                (Some(value), Some(ty)) => {
                    let value = super::print_scheduled::fill(ty, value);
                    format!("{} is `fill {value}` where nothing is stored", line.name)
                }
                _ => format!("every row of {} is stored, so it has no `fill`", line.name),
            });
        }
        Ok(())
    }

    /// `{s, pop}[r][c]`, which are fields of another frame at the dimensions of the header.
    fn copies(
        &mut self,
        left: &Left<'a>,
        draft: &mut Draft<'a>,
        (name, of): (&Name, &Scheduled),
        [top, nested]: [&[(Option<Name>, Option<Dimension>)]; 2],
    ) -> Result<()> {
        self.shared.text.expect("{")?;
        let at = self.shared.text;
        let fields = self.shared.names("}")?;
        let Some(first) = fields.first() else {
            return at.expected("a field");
        };
        for field in &fields {
            if of.field(field).is_none() {
                return at.error(format!("{name} has no field {field}"));
            }
        }
        let input = self.subscripted(draft, name, of, Some(first))?;
        let var = |over: &Option<Dimension>| {
            let mut vars = draft.vars.iter().filter(|(_, other)| other == over);
            match (over, vars.next(), vars.next()) {
                (Some(_), Some((var, _)), None) => Ok(var.clone()),
                _ => left.at.error(format!(
                    "{name} is not read at one variable for each dimension"
                )),
            }
        };
        let written = top.iter().map(|(_, over)| Ok(At::Var(var(over)?)));
        let written = written.collect::<Result<_>>()?;
        let inside = nested
            .iter()
            .map(|(role, over)| Ok((role.clone(), var(over)?)));
        let inside: Vec<_> = inside.collect::<Result<_>>()?;
        draft.top = Some(written);
        for field in fields {
            let read = FieldRef::new(&input, &field);
            let body = match of.field(&field).map(|field| &field.ty) {
                Some(FieldType::Index(_)) => ScheduledBody::Index(Subscript::Through(read)),
                _ => ScheduledBody::Term(Term::value(Expr::Field(read))),
            };
            draft.outputs.push(Line {
                at,
                name: field,
                nested: inside.clone(),
                sparse: None,
                numbered: vec![],
                is_named: true,
                aggregator: None,
                body,
                arrow: None,
                fill: None,
                over: vec![],
            });
        }
        Ok(())
    }

    /// A bracket, with a subscript for each of these roles, and whether they are named: `[r]` or
    /// `[row: c, col: c2]`.
    fn places(
        &mut self,
        draft: &mut Draft<'a>,
        roles: &[(Option<Name>, Option<Dimension>)],
    ) -> Result<(Vec<At>, bool)> {
        let start = self.shared.text;
        self.shared.text.expect("[")?;
        let mut places: Vec<Option<At>> = roles.iter().map(|_| None).collect();
        let mut named = 0;
        let mut count = 0;
        while !self.shared.text.eat("]") {
            if count > 0 {
                self.shared.text.expect(",")?;
            }
            let slot = self.shared.text;
            let place = match slot.is_name_before(":") {
                true => {
                    named += 1;
                    let role = self.shared.text.name()?;
                    self.shared.text.expect(":")?;
                    let place = roles
                        .iter()
                        .position(|(other, _)| *other == Some(role.clone()));
                    if place.is_none() {
                        return slot.error(format!("there is no role {role} here"));
                    }
                    place
                }
                false => Some(count).filter(|place| *place < roles.len()),
            };
            let Some(place) = place else { break };
            if places[place].is_some() {
                return slot.error("this role has a subscript already");
            }
            places[place] = Some(self.subscript(draft, roles[place].1.as_ref())?);
            count += 1;
        }
        if named > 0 && named < count {
            return start.error("either every role is named here, or none is");
        }
        match places.into_iter().collect::<Option<Vec<At>>>() {
            Some(places) => Ok((places, named > 0 || count == 0)),
            None => start.error(format!(
                "this needs a subscript for each of {} columns",
                roles.len()
            )),
        }
    }

    /// `r`, `C.up[][c]`, `gene = F.gene[r]` or `(contig, pos) = (F.contig[r], F.pos[r])`.
    fn subscript(&mut self, draft: &mut Draft<'a>, over: Option<&Dimension>) -> Result<At> {
        let text = self.shared.text;
        let mut ahead = text;
        let is_tuple = ahead.eat("(") && !ahead.is_name_before(".");
        if is_tuple || (text.is_name_before("=")) {
            let names = match is_tuple {
                true => {
                    self.shared.text.expect("(")?;
                    self.shared.names(")")?
                }
                false => vec![self.shared.text.name()?],
            };
            if let ([block, place], false) = (&names[..], self.shared.text.next_is("=")) {
                let pair = [block, place].map(Name::clone);
                pair.iter().for_each(|var| draft.var(var, None));
                return Ok(At::Flat(pair));
            }
            self.shared.text.expect("=")?;
            return Ok(At::Lookup(names, self.reads(draft)?));
        }
        if ahead.next_is("(") || text.next_is("(") || text.is_name_before(".") {
            return Ok(At::Through(self.maybe_missing(draft)?));
        }
        let name = self.shared.text.name()?;
        draft.var(&name, over);
        Ok(At::Var(name))
    }

    /// One read, or several in brackets.
    fn reads(&mut self, draft: &mut Draft<'a>) -> Result<Vec<FieldRef>> {
        let are_in_brackets = self.shared.text.eat("(");
        let mut reads = vec![self.maybe_missing(draft)?];
        while are_in_brackets && !self.shared.text.eat(")") {
            self.shared.text.expect(",")?;
            reads.push(self.maybe_missing(draft)?);
        }
        Ok(reads)
    }

    /// `F.x[r]`, or `(S.x[key = F.k[r]] else NA)`.
    fn maybe_missing(&mut self, draft: &mut Draft<'a>) -> Result<FieldRef> {
        let is_in_brackets = self.shared.text.eat("(");
        let (name, frame) = self.shared.known_frame()?;
        let field = self.field(draft, &name, &frame, is_in_brackets)?;
        if is_in_brackets {
            self.shared.text.expect(")")?;
        }
        Ok(field)
    }

    /// The rest of `F.x[r][c]`, after the name of the frame. If it is read where it has nothing, `else NA` is next.
    /// Those two are in parentheses, since an `if` has the word too.
    fn field(
        &mut self,
        draft: &mut Draft<'a>,
        name: &Name,
        frame: &Scheduled,
        is_in_brackets: bool,
    ) -> Result<FieldRef> {
        self.shared.text.expect(".")?;
        let at = self.shared.text;
        let field = self.shared.text.name()?;
        if frame.field(&field).is_none() {
            return at.error(format!("{name} has no field {field}"));
        }
        let input = self.subscripted(draft, name, frame, Some(&field))?;
        if draft.known_input(&input).lookup().is_some() {
            let mut after = self.shared.text;
            if !after.eat_word("else") || !after.eat_word("NA") || after.next_is(":") {
                return self
                    .shared
                    .text
                    .expected("`else NA`, for where there is no such row");
            }
            self.shared.text = after;
            return Ok(FieldRef::new(&input, &field));
        }
        let mut fill = None;
        let ty = frame.field(&field).and_then(|field| field.value_type());
        if let Some(ty) = ty
            && is_in_brackets
            && self.shared.text.eat_word("else")
        {
            fill = Some(self.fill(ty)?);
        }
        let read = FieldRef::new(&input, &field);
        draft.reads.push((at, read.clone(), fill));
        Ok(read)
    }

    /// The brackets of a frame, and of one of its fields. Returns what the statement calls the input.
    fn subscripted(
        &mut self,
        draft: &mut Draft<'a>,
        name: &Name,
        frame: &Scheduled,
        field: Option<&Name>,
    ) -> Result<Name> {
        let start = self.shared.text;
        let top = frame.top().iter().map(|top| (&top.role, &top.dimension));
        let nested = field.and_then(|field| frame.field(field));
        let nested = nested.map_or(&[][..], |field| &field.nested);
        let nested = nested.iter().map(|(role, over)| (role, over));
        let mut at: Vec<(Name, At)> = Vec::new();
        let mut is_named = true;
        for (i, roles) in [top.collect::<Vec<_>>(), nested.collect()]
            .iter()
            .enumerate()
        {
            if i == 1 && roles.is_empty() {
                break;
            }
            let known = roles
                .iter()
                .map(|&(role, over)| (Some(role.clone()), Some(over.clone())));
            let (places, are_named) = self.places(draft, &known.collect::<Vec<_>>())?;
            is_named &= are_named;
            at.extend(roles.iter().map(|&(role, _)| role.clone()).zip(places));
        }
        if !is_named && is_repeated(frame, field) {
            return start.error(NEEDS_ROLES);
        }
        if at.iter().any(|(_, at)| matches!(at, At::Flat(_))) {
            return start.error("a block and a place in it are read in two brackets");
        }
        Ok(draft.input(name, frame, at))
    }

    fn expr(&mut self, draft: &mut Draft<'a>) -> Result<Expr> {
        let mut text = self.shared.text;
        let read = parse_expr(&mut text, &mut |text, name| {
            let Some(frame) = self.shared.frames.get(&name).cloned() else {
                return text.error(format!("no frame before this is called {name}"));
            };
            self.shared.text = *text;
            let field = self.field(draft, &name, &frame, text.is_opened_before(&name));
            *text = self.shared.text;
            field.map(Expr::Field)
        })?;
        self.shared.text = text;
        Ok(read)
    }

    /// `x[r][c] <- sum(F.y[r][c])  over …  for …  where …  fill …`
    fn line(
        &mut self,
        draft: &mut Draft<'a>,
        roles: &[(Option<Name>, Option<Dimension>)],
    ) -> Result<()> {
        let at = self.shared.text;
        let mut line = None;
        if !at.next_is("[") {
            let name = self.shared.text.name()?;
            line = Some(Line {
                at,
                name,
                nested: vec![],
                sparse: None,
                numbered: vec![],
                is_named: true,
                aggregator: None,
                body: ScheduledBody::Term(Term::of(vec![])),
                arrow: None,
                fill: None,
                over: vec![],
            });
        } else if !draft.outputs.is_empty() || draft.top.is_some() {
            return self.shared.text.expected("the name of a field");
        }
        let place = self.shared.text;
        let (top, is_named) = self.places(draft, roles)?;
        if draft.top.as_ref().is_some_and(|first| *first != top) {
            return place.error("the lines of a frame write to one row, and this is another");
        }
        draft.top = Some(top);
        let Some(mut line) = line else {
            let mut seen = Vec::new();
            for (_, over) in roles {
                if !is_named && over.is_some() && seen.contains(&over) {
                    return place.error(NEEDS_ROLES);
                }
                seen.push(over);
            }
            // Only a row that is there, in a frame without fields.
            let mut nothing = Line {
                at,
                name: "".into(),
                nested: vec![],
                sparse: None,
                numbered: vec![],
                is_named: true,
                aggregator: None,
                body: ScheduledBody::Branches(vec![]),
                arrow: None,
                fill: None,
                over: vec![],
            };
            self.clauses(draft, &mut nothing)?;
            return match self.shared.text.next_is("}") {
                true => Ok(()),
                false => self.shared.text.expected("`}`"),
            };
        };
        line.is_named = is_named;
        if self.shared.text.eat("[") {
            while !self.shared.text.eat("]") {
                if !line.nested.is_empty() {
                    self.shared.text.expect(",")?;
                }
                let place = self.shared.text;
                let mut after = place;
                let is_sparse = after.eat_word(SPARSE) && !after.next_is("]");
                if is_sparse {
                    self.shared.text = after;
                }
                let mut role = None;
                let mut var = self.shared.text.name()?;
                if is_sparse {
                    // `sparse v : variant`, or `sparse row: v : variant`
                    self.shared.text.expect(":")?;
                    let mut encoding = self.stored_as()?;
                    if self.shared.text.eat(":") {
                        role = Some(var);
                        var = encoding.into();
                        encoding = self.stored_as()?;
                    }
                    line.sparse = Some((place, encoding));
                } else if self.shared.text.eat(":") {
                    // `r : row`, `role: r` or `role: r : row`
                    if self.grid_of(&var).is_none() {
                        role = Some(var);
                        var = self.shared.text.name()?;
                    }
                    if role.is_none() || self.shared.text.eat(":") {
                        line.numbered.push((var.clone(), self.stored_as()?));
                    }
                }
                draft.var(&var, None);
                line.nested.push((role, var));
            }
        }
        if self.shared.text.eat(":") {
            line.arrow = Some(self.shared.arrow()?);
        }
        if self.shared.text.eat("<-") {
            line.aggregator = Some(self.shared.text.name()?);
            self.shared.text.expect("(")?;
            let mut args = Vec::new();
            while !self.shared.text.eat(")") {
                if !args.is_empty() {
                    self.shared.text.expect(",")?;
                }
                args.push(self.expr(draft)?);
            }
            line.body = ScheduledBody::Term(Term::of(args));
        } else {
            self.shared.text.expect("=")?;
            line.body = match &line.arrow {
                Some(_) => self.coordinate(draft)?,
                None => ScheduledBody::Term(Term::value(self.expr(draft)?)),
            };
        }
        self.clauses(draft, &mut line)?;

        // The same field again is another branch of it.
        let known = draft
            .outputs
            .iter_mut()
            .find(|other| other.name == line.name);
        let Some(known) = known else {
            draft.outputs.push(line);
            return Ok(());
        };
        if known.aggregator != line.aggregator || known.nested != line.nested || line.fill.is_some()
        {
            let problem = format!(
                "{} is there twice, with other brackets or another aggregator",
                line.name
            );
            return at.error(problem);
        }
        let terms = [&known.body, &line.body].map(ScheduledBody::terms);
        if line.aggregator.is_none() || terms[1].is_empty() {
            return at.error(format!(
                "{} is there twice, and nothing combines them",
                line.name
            ));
        }
        known.body = ScheduledBody::Branches(terms.concat());
        Ok(())
    }

    /// What an index field gets: `c`, `C.up[c]`, `lookup(F.gene[r] in T.name)` or `point(F.rid[r] in genome)`.
    fn coordinate(&mut self, draft: &mut Draft<'a>) -> Result<ScheduledBody<Expr>> {
        let word = self.shared.text.word();
        let mut after = self.shared.text;
        after.eat_word(word);
        if !matches!(word, "lookup" | "point") || !after.eat("(") {
            return match self.subscript(draft, None)? {
                At::Var(var) => Ok(ScheduledBody::Index(Subscript::Var(var))),
                At::Through(field) => Ok(ScheduledBody::Index(Subscript::Through(field))),
                At::Lookup(..) | At::Flat(_) => {
                    self.shared.text.expected("a coordinate before this")
                }
            };
        }
        self.shared.text = after;
        if word == "point" {
            let locus = self.maybe_missing(draft)?;
            self.word("in")?;
            let at = self.shared.text;
            let id = self.shared.text.name()?;
            self.shared.text.expect(")")?;
            let genome = self.shared.dimension(at, &id)?.dimension.clone();
            return Ok(ScheduledBody::Point(locus, genome));
        }
        let at = self.reads(draft)?;
        self.word("in")?;
        let is_tuple = self.shared.text.eat("(");
        let mut key = Vec::new();
        loop {
            let (name, frame) = self.shared.known_frame()?;
            self.shared.text.expect(".")?;
            let field = self.shared.text.name()?;
            key.push(FieldRef::new(&draft.whole(&name, &frame), &field));
            if !is_tuple || !self.shared.text.eat(",") {
                break;
            }
        }
        if is_tuple {
            self.shared.text.expect(")")?;
        }
        let lookup = Lookup { at, key };
        let body = match self.shared.text.eat(",") {
            true => {
                self.word("contains")?;
                ScheduledBody::Interval(lookup)
            }
            false => ScheduledBody::Lookup(lookup),
        };
        self.shared.text.expect(")")?;
        Ok(body)
    }

    fn clauses(&mut self, draft: &mut Draft<'a>, line: &mut Line<'a>) -> Result<()> {
        loop {
            let at = self.shared.text;
            let word = at.word();
            match word {
                "over" | "for" => {
                    self.shared.text.eat_word(word);
                    let mut names = vec![self.shared.text.name()?];
                    while self.shared.text.eat(",") {
                        names.push(self.shared.text.name()?);
                    }
                    let mut has_more = self.shared.text.eat_word("in");
                    while has_more {
                        self.listing(draft, &names)?;
                        has_more = self.shared.text.eat(",");
                    }
                    let is_there = |name: &Name| draft.vars.iter().any(|(var, _)| var == name);
                    if let Some(name) = names.iter().find(|name| !is_there(name)) {
                        let problem =
                            format!("no frame here is read at {name}, so it needs an `in`");
                        return at.error(problem);
                    }
                    if word == "over" {
                        line.over = names;
                    }
                }
                "weight" if measure(&mut self.shared.text.clone())?.is_some() => {
                    let found = measure(&mut self.shared.text)?;
                    match &mut line.body {
                        ScheduledBody::Term(term) if term.measure.is_none() => {
                            term.measure = found;
                        }
                        ScheduledBody::Term(_) => return at.error("a line has one measure"),
                        _ => return at.error("a coordinate has no weight"),
                    }
                }
                "where" | "weight" => {
                    self.shared.text.eat_word(word);
                    let weight = self.expr(draft)?;
                    match &mut line.body {
                        ScheduledBody::Term(term) if term.weight.is_none() => {
                            term.weight = Some(weight);
                        }
                        ScheduledBody::Term(_) => {
                            return at
                                .error("a condition and a weight in one line are not built yet");
                        }
                        _ => return at.error("a coordinate has no weight"),
                    }
                }
                "fill" => {
                    self.shared.text.eat_word(word);
                    let place = self.shared.text;
                    let mut after = place;
                    let is_missing = after.eat_word("NA") && !after.next_is(":");
                    let value = match is_missing {
                        true => {
                            self.shared.text = after;
                            Value::NA
                        }
                        false => parse_literal(&mut self.shared.text)?.1,
                    };
                    line.fill = Some((place, value));
                }
                _ => return Ok(()),
            }
        }
    }

    /// What lists some variables: `F`, `F[st, r]` or `F.x[r][c]`.
    fn listing(&mut self, draft: &mut Draft<'a>, names: &[Name]) -> Result<()> {
        let at = self.shared.text;
        let (name, frame) = self.shared.known_frame()?;
        if self.shared.text.next_is(".") {
            return self.field(draft, &name, &frame, false).map(|_| ());
        }
        if self.shared.text.next_is("[") {
            return self.subscripted(draft, &name, &frame, None).map(|_| ());
        }
        let ([var], [top]) = (names, frame.top()) else {
            return at.error(format!("{name} needs its subscripts here"));
        };
        draft.var(var, Some(&top.dimension));
        draft.input(
            &name,
            &frame,
            vec![(top.role.clone(), At::Var(var.clone()))],
        );
        Ok(())
    }

    /// The frame that a statement makes, before what is said of how it is run.
    fn built(
        &self,
        left: &Left<'a>,
        mut draft: Draft<'a>,
        lines: &[Line<'a>],
        roles: &[(Option<Name>, Option<Dimension>)],
        extends: Option<Name>,
    ) -> Result<Scheduled> {
        let Some(places) = draft.top.take() else {
            return left.at.error(format!("{} has no line", left.name));
        };
        let mut top = Vec::new();
        let mut kept: Vec<Name> = Vec::new();
        for (i, ((role, over), at)) in roles.iter().zip(&places).enumerate() {
            let target = match at {
                At::Var(var) => {
                    draft.varies(&ScheduledSubscript::Var(var.clone()), &mut kept);
                    Target::Var(var.clone())
                }
                At::Through(field) => {
                    draft.varies(&ScheduledSubscript::Through(field.clone()), &mut kept);
                    Target::Through(field.clone())
                }
                At::Flat([block, place]) => {
                    kept.extend([block, place].map(Name::clone));
                    Target::Flat {
                        block: block.clone(),
                        place: place.clone(),
                    }
                }
                At::Lookup(key, at) => {
                    if key.len() != at.len() {
                        return left.at.error("a key has a value for each of its fields");
                    }
                    for field in at {
                        draft.varies(&ScheduledSubscript::Through(field.clone()), &mut kept);
                    }
                    Target::Group(key.iter().cloned().zip(at.iter().cloned()).collect())
                }
            };
            let is_group = matches!(target, Target::Group(_));
            if is_group == over.is_some() {
                let slot = &left.top.as_ref().expect("it extends nothing")[i];
                return slot.at.error(match is_group {
                    true => format!(
                        "the groups are a new dimension, and {} is an old one",
                        slot.id
                    ),
                    false => format!("no dimension is called {}", slot.id),
                });
            }
            // Groups have the label of what is grouped.
            let grouped = kept.last().and_then(|var| self.over(&draft, var));
            let label = grouped.map(|over| over.label().clone());
            let role = role.clone().or(label);
            top.push((role.unwrap_or_else(|| THIS.into()), target));
        }

        // Each output in the order in which it reduces its variables.
        let mut orders = Vec::new();
        for line in lines {
            let is_reduced = |var: &&Name| {
                !kept.contains(var) && !line.nested.iter().any(|(_, other)| other == *var)
            };
            let vars = draft.vars.iter().map(|(var, _)| var);
            let reduced: Vec<Name> = vars.filter(is_reduced).cloned().collect();
            let is_every = |names: &[Name]| {
                names.len() == reduced.len() && names.iter().all(|name| reduced.contains(name))
            };
            if let Some(name) = line.over.iter().find(|name| !reduced.contains(name)) {
                return line
                    .at
                    .error(format!("{name} is kept, so it is not after `over`"));
            }
            let has_order = is_every(&line.over);
            if has_order && reduced.len() > 1 {
                let places = draft.vars.iter().enumerate();
                let places = places.filter(|(_, (var, _))| line.over.contains(var));
                let places: Vec<usize> = places.map(|(i, _)| i).collect();
                let vars = line.over.iter().map(|name| {
                    let mut vars = draft.vars.iter();
                    vars.find(|(var, _)| var == name)
                        .expect("it is one")
                        .clone()
                });
                let vars: Vec<_> = vars.collect();
                for (place, var) in places.into_iter().zip(vars) {
                    draft.vars[place] = var;
                }
            }
            orders.push((reduced.len(), has_order));
        }

        let mut vars = Vec::new();
        for (var, over) in &draft.vars {
            match over {
                Some(over) => vars.push((var.clone(), over.clone())),
                None => {
                    return left
                        .at
                        .error(format!("nothing in {} is read at {var}", left.name));
                }
            }
        }
        let outputs = lines.iter().map(|line| {
            let nested = line.nested.iter().map(|(role, var)| {
                let over = self.over(&draft, var).expect("every variable has one");
                (role.as_ref().unwrap_or(over.label()).clone(), var.clone())
            });
            ScheduledOutput {
                name: line.name.clone(),
                nested: nested.collect(),
                aggregator: line.aggregator.clone(),
                body: line.body.clone(),
            }
        });
        let outputs: Vec<_> = outputs.collect();
        let statement = ScheduledStatement {
            extends,
            vars,
            inputs: draft.inputs,
            top,
            outputs,
        };
        let frame = Scheduled::statement(statement).map_err(|error| wrong(left, &error))?;
        for (at, read, said) in &draft.reads {
            let input = lines_input(&frame, read);
            let found = input.filter(|_| frame.is_optional(&read.input));
            let found = found.and_then(|input| input.frame.fill(&read.field));
            if said.as_ref() != found {
                return at.error(match found {
                    Some(_) => format!(
                        "{} is read where it has nothing, so it needs an `else`",
                        read.field
                    ),
                    None => format!(
                        "{} is read only where it is stored, so it has no `else`",
                        read.field
                    ),
                });
            }
        }
        let ScheduledKind::Statement(statement) = frame.kind() else {
            unreachable!("a statement was built");
        };
        for ((output, line), (reduced, has_order)) in
            statement.outputs.iter().zip(lines).zip(orders)
        {
            let mut terms = output.body.terms().iter();
            let is_ordered = terms.any(|term| is_ordered(output.aggregator.as_ref(), term));
            if reduced < 2 || !is_ordered {
                continue;
            }
            if !has_order {
                return line.at.error(format!(
                    "what {} gets depends on the order of its variables, so they have to be after `over`",
                    line.name
                ));
            }
            let vars = statement.vars.iter().map(|(var, _)| var);
            if !vars.filter(|var| line.over.contains(var)).eq(&line.over) {
                return line
                    .at
                    .error("another line has its variables in another order");
            }
        }
        Ok(frame)
    }

    fn over<'b>(&self, draft: &'b Draft<'a>, var: &Name) -> Option<&'b Dimension> {
        let mut vars = draft.vars.iter();
        vars.find(|(name, _)| name == var)?.1.as_ref()
    }
}

/// An input of the statement that a frame is.
fn lines_input<'b>(frame: &'b Scheduled, read: &FieldRef) -> Option<&'b ScheduledInput> {
    let ScheduledKind::Statement(statement) = frame.kind() else {
        return None;
    };
    statement.input(&read.input).ok()
}

/// A frame that the type checker does not accept.
fn wrong(left: &Left, error: &FrameError) -> ParseError {
    match left.at.error::<()>(format!("{}: {error}", left.name)) {
        Err(error) => error,
        Ok(()) => unreachable!("it is an error"),
    }
}

/// A whole number that is not negative.
fn number(text: &mut Cursor) -> Result<usize> {
    let rest = text.rest();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    match rest[..end].parse() {
        Ok(number) => {
            text.pass(end);
            Ok(number)
        }
        Err(_) => text.expected("a number"),
    }
}
