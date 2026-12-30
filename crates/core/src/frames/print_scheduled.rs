//! Printing scheduled frames, in the notation that [`parse_scheduled`](super::parse_scheduled) reads.
//!
//! It is the notation of [`print`](super::print) with more in it. A frame is one relation. The first bracket
//! has its columns, and the second has places in the value on a row. `grids:` says how dimensions are cut
//! into blocks. All that changes how a frame is run is there, and nothing is in a comment.
//!
//! Subscripts are in the order of the brackets, which a scheduled frame has. A role is named if it is not the
//! label of its dimension.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Formatter, from_fn};

use super::parse::BASE_PAIRS;
use super::print::{
    DIMENSION_WORDS, FRAME_WORDS, LINE, arrow, block, capitalized, is_ordered, letter, numbered,
    signature, source,
};
use super::reads::{Listing, Reads, Vars, varies};
use super::scheduled::boxes;
use super::{
    Cuts, Dimension, FieldType, FrameKind, Lookup, Measure, Places, ReadPart, ReadStrips,
    Scheduled, ScheduledAction, ScheduledBody, ScheduledInput, ScheduledKind, ScheduledOutput,
    ScheduledStatement, ScheduledSubscript, SourceId, Subscript, Target, Term, Tiles, TopLevel,
};
use crate::expr::{FieldRef, TypedExpr, TypedKind, write_literal};
use crate::layout::{Coord, Stored};
use crate::text::{Written, listed};
use crate::types::{HailType, Name, Value};

/// What the strips of a stored dataset are called after `by`.
pub(super) const STRIPS: &str = "strips";

/// What is before a nested variable whose lists have only some of its places.
pub(super) const SPARSE: &str = "sparse";

/// `{action:#}` writes the facts of an index field into its arrow.
impl fmt::Display for ScheduledAction {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let names = Names::new(self, f.alternate());
        names.write_dimensions(f)?;
        for frame in &names.frames {
            names.write_frame(f, frame)?;
        }
        let ScheduledAction::Collect(frame) = self;
        writeln!(f, "collect {}", names.frame(frame))
    }
}

/// A relation alone prints as its fields, `[row] {AF, GT[col]}`.
impl fmt::Display for Scheduled {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write_alone(f, self, &Name::to_string)
    }
}

/// The same, with what each ragged role depends on: `[st, cb] {DP[row in st, col in cb]}`.
impl fmt::Debug for Scheduled {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write_alone(f, self, &|role| match self.depends_on(role) {
            [] => role.to_string(),
            others => format!("{role} in {}", listed(others)),
        })
    }
}

fn write_alone(
    f: &mut Formatter<'_>,
    frame: &Scheduled,
    write: &dyn Fn(&Name) -> String,
) -> fmt::Result {
    let top = frame.top().iter().map(|top| write(&top.role));
    let fields = frame.fields().iter().map(|field| {
        let nested = field.nested.iter().map(|(role, _)| write(role));
        format!("{}{}", field.name, nested_bracket(nested.collect()))
    });
    let fields: Vec<String> = fields.collect();
    write!(f, "{} {{{}}}", bracket(top.collect()), fields.join(", "))
}

/// Whether a field, or the rows of a frame, have a dimension twice. Then each subscript has the name of its
/// role, since the dimension does not tell which one it is.
pub(super) fn is_repeated(frame: &Scheduled, field: Option<&Name>) -> bool {
    let nested = field.and_then(|field| frame.field(field));
    let nested = nested.map_or(&[][..], |field| &field.nested);
    let top = frame.top().iter().map(|top| &top.dimension);
    let mut seen = HashSet::new();
    let mut all = top.chain(nested.iter().map(|(_, over)| over));
    !all.all(|over| seen.insert(over))
}

/// `c`, or `row: c`.
fn subscript(role: &Name, at: &str, is_named: bool) -> String {
    match is_named {
        true => format!("{}: {at}", Written(role)),
        false => at.to_string(),
    }
}

#[expect(clippy::needless_pass_by_value, reason = "they are written only here")]
fn bracket(places: Vec<String>) -> String {
    format!("[{}]", places.join(", "))
}

/// The second bracket, which is left out if nothing is in it.
fn nested_bracket(places: Vec<String>) -> String {
    match places.is_empty() {
        true => String::new(),
        false => bracket(places),
    }
}

/// The value of a literal, which says its type unless it is `NA` and the type is known.
pub(super) fn literal(ty: &HailType, value: &Value) -> String {
    from_fn(|f| write_literal(f, ty, value)).to_string()
}

pub(super) fn fill(ty: &HailType, value: &Value) -> String {
    match value {
        Value::NA => "NA".into(),
        value => literal(ty, value),
    }
}

/// How the coordinates of a column are stored, if a header says so: `row1 : kept`.
pub(super) enum Encoding<'a> {
    Kept,
    Run,
    Flat(&'a Dimension),
    /// The key is the coordinate, or it is a new one.
    Key(String),
}

pub(super) fn encoding<'a>(frame: &Scheduled, top: &'a TopLevel) -> Option<Encoding<'a>> {
    match frame.kind() {
        ScheduledKind::Sort { .. } if top.coord == Coord::Position => {
            Some(Encoding::Key(signature(top.dimension.kind())))
        }
        _ => encoding_of(&top.coord, &top.dimension),
    }
}

/// The same for a coordinate that is in a column, or in a list next to those of the fields.
pub(super) fn encoding_of<'a>(coord: &Coord, dimension: &'a Dimension) -> Option<Encoding<'a>> {
    match coord {
        Coord::Position => None,
        Coord::Kept => Some(Encoding::Kept),
        Coord::Run => Some(Encoding::Run),
        Coord::Flat => Some(Encoding::Flat(dimension.flat())),
        Coord::Key(_) => Some(Encoding::Key(signature(dimension.kind()))),
    }
}

/// What the text calls everything.
struct Names<'a> {
    /// In the order they are printed.
    frames: Vec<&'a Scheduled>,
    of: HashMap<&'a Scheduled, Name>,
    /// Those that no frame of the action makes, in the order they are listed.
    given: Vec<&'a Dimension>,
    /// The places in the blocks of each grid, and what cuts it.
    grids: Vec<(&'a Dimension, String)>,
    dimensions: HashMap<&'a Dimension, Name>,
    short: bool,
}

/// The outputs that a statement starts with which are fields of one input under their own names, all read at
/// one place. They are written as `K [][col1] = C1.{s, pop}[c1]`.
struct Copied<'a> {
    input: &'a ScheduledInput,
    count: usize,
    first: &'a FieldRef,
}

impl<'a> Copied<'a> {
    fn new(statement: &'a ScheduledStatement) -> Option<Copied<'a>> {
        if statement.extends.is_some() {
            return None;
        }
        let copied = |output: &'a ScheduledOutput| {
            let field = match &output.body {
                ScheduledBody::Term(Term {
                    args,
                    weight: None,
                    measure: None,
                }) => match args.first()?.kind() {
                    TypedKind::Field(field) => field,
                    _ => return None,
                },
                ScheduledBody::Index(Subscript::Through(field)) => field,
                _ => return None,
            };
            (output.aggregator.is_none() && field.field == output.name).then_some(field)
        };
        let nested = |field: &FieldRef| &statement.field(field).expect("it was found").nested;
        let one = statement.outputs.first()?;
        let first = copied(one)?;
        let input = statement.input(&first.input).ok()?;
        let is_there = |output: &&'a ScheduledOutput| {
            output.nested == one.nested
                && copied(output).is_some_and(|field| {
                    field.input == first.input && nested(field) == nested(first)
                })
        };
        let count = statement.outputs.iter().take_while(is_there).count();

        // The dimensions say which variable is written where.
        let top = statement.top.iter().map(|(_, target)| target.var());
        let mut vars: Vec<&Name> = top.collect::<Option<_>>()?;
        vars.extend(one.nested.iter().map(|(_, var)| var));
        let read = varies(statement, input, Some(&first.field))?;
        let over: HashSet<&Dimension> = read
            .iter()
            .filter_map(|var| statement.dimension(var).ok())
            .collect();
        let is_plain = input.lookup().is_none() && over.len() == read.len();
        let unique: HashSet<&Name> = vars.iter().copied().collect();
        (is_plain && unique.len() == vars.len() && unique.is_subset(&read)).then_some(Copied {
            input,
            count,
            first,
        })
    }
}

impl<'a> Names<'a> {
    fn new(action: &'a ScheduledAction, short: bool) -> Names<'a> {
        let mut names = Names {
            frames: action.frames(),
            of: HashMap::new(),
            given: vec![],
            grids: vec![],
            dimensions: HashMap::new(),
            short,
        };
        names.name_dimensions();
        names.name_frames();
        names
    }

    /// A dimension has its label, blocks have what their role is called, and places in a block have the first
    /// letter of what is cut.
    fn name_dimensions(&mut self) {
        let mut all: Vec<&Dimension> = Vec::new();
        let mut roles: HashSet<&Name> = HashSet::new();
        let mut cut: HashMap<&Dimension, String> = HashMap::new();
        for frame in &self.frames {
            let nested = frame.fields().iter().flat_map(|field| &field.nested);
            let top = frame.top().iter().map(|top| (&top.role, &top.dimension));
            let held = frame.fields().iter().filter_map(|field| match &field.ty {
                FieldType::Index(ty) => Some(&ty.into),
                FieldType::Value(_) => None,
            });
            for (role, dimension) in top.chain(nested.map(|(role, over)| (role, over))) {
                roles.insert(role);
                all.push(dimension);
                all.push(dimension.flat());
            }
            all.extend(held.flat_map(|into| [into, into.flat()]));
            if let ScheduledKind::Tiles(tiles) = frame.kind() {
                let nested = frame.fields()[0].nested.iter().map(|(_, over)| over);
                let sizes = [
                    format!("blocks({} per partition)", tiles.rows),
                    format!("blocks({})", tiles.cols),
                ];
                cut.extend(nested.zip(sizes));
            }
        }
        let mut seen = HashSet::new();
        all.retain(|dimension| seen.insert(*dimension));
        let is_blocks = |dimension: &Dimension| {
            let mut grids = all.iter().filter_map(|other| other.grid());
            grids.any(|grid| grid.blocks() == dimension)
        };
        let labels: HashSet<&Name> = all.iter().map(|dimension| dimension.label()).collect();
        let mut taken: HashSet<Name> = HashSet::new();
        // Places are last, so that a dimension that has a letter for its label keeps it.
        let (places, others): (Vec<&Dimension>, Vec<_>) =
            all.iter().partition(|dimension| dimension.grid().is_some());
        for dimension in others.iter().chain(&places) {
            let is_place = dimension.grid().is_some();
            let label = dimension.label();
            let base = match is_place {
                true => letter(label, dimension.domain().is_some()),
                false => label.to_string(),
            };
            let id = numbered(&base, 1, |id| {
                let is_free = !taken.contains(id) && !DIMENSION_WORDS.contains(&id);
                let id = &Name::from(id);
                let is_other = labels.contains(id) || is_place && roles.contains(id);
                is_free && (**id == *base && !is_place || !is_other)
            });
            taken.insert(id.clone());
            self.dimensions.insert(dimension, id);
        }
        let given = others.iter().copied().filter(|dimension| {
            let is_given = dimension.stored().is_some() || dimension.domain().is_some();
            is_given && !is_blocks(dimension)
        });
        self.given = given.collect();
        let grids = places.into_iter().map(|places| {
            let by = cut.get(places).cloned().unwrap_or_else(|| {
                // One that no frame of the action makes cannot be read back.
                match places.stored() {
                    Some((source, _)) => format!("{}.{STRIPS}", source_of(source)),
                    None => "?".into(),
                }
            });
            (places, by)
        });
        self.grids = grids.collect();
    }

    /// What is made from one frame has its name with a number after it, and what is computed from several is an
    /// `F`.
    fn name_frames(&mut self) {
        let mut letters: HashMap<&Scheduled, Name> = HashMap::new();
        let mut taken: HashSet<Name> = HashSet::new();
        for frame in self.frames.clone() {
            let stored = |frame: &super::Frame| match frame.kind() {
                FrameKind::Read { name, .. } => name.clone(),
                _ => unreachable!("only stored frames are read"),
            };
            let of_statement = |statement: &'a ScheduledStatement| {
                let base = statement.extends.as_ref();
                let base = base.map(|base| &statement.input(base).expect("it was found").frame);
                let is_group = |(_, target): &(Name, Target)| matches!(target, Target::Group(_));
                match base.or_else(|| Some(&Copied::new(statement)?.input.frame)) {
                    Some(of) => letters[of].clone(),
                    None if statement.top.iter().any(is_group) => "G".into(),
                    None => "F".into(),
                }
            };
            let letter: Name = match frame.kind() {
                ScheduledKind::Read { parts, .. } => match &parts[..] {
                    [only] => stored(&only.frame),
                    _ => "F".into(),
                },
                ScheduledKind::Strips(read) => stored(&read.frame),
                ScheduledKind::Blocks(_) => "B".into(),
                ScheduledKind::Points => capitalized(frame.top()[0].dimension.label()),
                ScheduledKind::Filter { of, .. }
                | ScheduledKind::Sort { of, .. }
                | ScheduledKind::Tiles(Tiles { of, .. }) => letters[of].clone(),
                ScheduledKind::Statement(statement) => of_statement(statement),
            };
            let name = numbered(&letter, 1, |name| {
                !taken.contains(name) && !FRAME_WORDS.contains(&name)
            });
            taken.insert(name.clone());
            letters.insert(frame, letter);
            self.of.insert(frame, name);
        }
    }

    fn frame(&self, frame: &Scheduled) -> String {
        Written(&self.of[frame]).to_string()
    }

    fn id(&self, dimension: &Dimension) -> String {
        Written(&self.dimensions[dimension]).to_string()
    }

    fn write_dimensions(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let given = self.given.iter();
        let given = given.map(|given| (self.id(given), signature(given.kind())));
        write_header(f, "dims", ":", given.collect())?;
        let grids = self.grids.iter().map(|(places, by)| {
            let grid = places.grid().expect("they are places in a block");
            let [blocks, places] = [grid.blocks(), places].map(|dimension| self.id(dimension));
            (
                self.id(grid.flat()),
                format!("({blocks}, {places}) by {by}"),
            )
        });
        write_header(f, "grids", "=", grids.collect())?;
        writeln!(f)
    }

    /// The first bracket of a frame that is made: `[row1 : kept]`.
    fn top(&self, frame: &Scheduled) -> String {
        let top = frame.top().iter().map(|top| {
            let written = self.role(&top.role, &top.dimension);
            self.stored_as(written, encoding(frame, top))
        });
        bracket(top.collect())
    }

    fn stored_as(&self, written: String, encoding: Option<Encoding>) -> String {
        match encoding {
            None => written,
            Some(Encoding::Kept) => format!("{written} : kept"),
            Some(Encoding::Run) => format!("{written} : run"),
            Some(Encoding::Flat(flat)) => format!("{written} : {}", self.id(flat)),
            Some(Encoding::Key(key)) => format!("{written} : {key}"),
        }
    }

    /// `row1`, or `role: row1` if the role is not the label of the dimension.
    fn role(&self, role: &Name, dimension: &Dimension) -> String {
        match role == dimension.label() {
            true => self.id(dimension),
            false => format!("{}: {}", Written(role), self.id(dimension)),
        }
    }

    fn write_frame(&self, f: &mut Formatter<'_>, frame: &Scheduled) -> fmt::Result {
        if frame.is_materialized() {
            writeln!(f, "@materialize")?;
        }
        let (this, top) = (self.frame(frame), self.top(frame));
        write!(f, "{this}")?;
        match frame.kind() {
            ScheduledKind::Read { parts, cuts } => {
                self.write_read(f, frame, parts, cuts.as_ref())?
            }
            ScheduledKind::Strips(read) => self.write_strips(f, frame, read)?,
            ScheduledKind::Filter { of, keep, index } => {
                write!(
                    f,
                    " {top} {{+ {} = coord}} = filter({}, ",
                    Written(index),
                    self.frame(of)
                )?;
                keep.write(f, &|f, read| write!(f, "{}", Written(&read.field)))?;
                f.write_str(")")?;
            }
            ScheduledKind::Sort { of, by, index } => {
                let by = by.iter().map(|by| format!(", {}", Written(by)));
                let by: String = by.collect();
                let added = format!("{}: {}", Written(index), self.arrow(frame, index));
                write!(f, " {top} {{+ {added}}} = sort({}{by})", self.frame(of))?;
            }
            ScheduledKind::Tiles(tiles) => {
                let blocks: Vec<_> = frame
                    .top()
                    .iter()
                    .map(|top| self.id(&top.dimension))
                    .collect();
                let of = self.frame(&tiles.of);
                let lines = frame.fields().iter().map(|field| {
                    let places = field.nested.iter().map(|(_, places)| self.id(places));
                    let places: Vec<_> = places.collect();
                    let name = Written(&field.name);
                    let pairs = blocks.iter().zip(&places);
                    let pairs: String = pairs
                        .map(|(block, place)| format!("[({block}, {place})]"))
                        .collect();
                    format!(
                        "{name}{}{} = {of}.{name}{pairs}",
                        bracket(blocks.clone()),
                        bracket(places)
                    )
                });
                let lines: Vec<String> = lines.collect();
                write!(f, " {top} = ")?;
                block(f, &[lines])?;
            }
            ScheduledKind::Blocks(grid) => {
                let (blocks, number) = (self.id(grid.blocks()), &frame.fields()[0].name);
                write!(f, " [{blocks}] {{{}}} = numbers({blocks})", Written(number))?;
            }
            ScheduledKind::Points => {
                let (genome, key) = (self.id(&frame.top()[0].dimension), &frame.fields()[0].name);
                write!(f, " [{genome}] {{{}}} = points({genome})", Written(key))?;
            }
            ScheduledKind::Statement(statement) => {
                WrittenStatement::new(self, frame, statement).write(f)?;
            }
        }
        match frame.tasks() {
            None => {}
            Some(1) => f.write_str(" in 1 task")?,
            Some(tasks) => write!(f, " in {tasks} tasks")?,
        }
        writeln!(f)
    }

    fn arrow(&self, frame: &Scheduled, index: &Name) -> String {
        match &frame.field(index).expect("the frame has it").ty {
            FieldType::Index(ty) => {
                let target = Written(&self.dimensions[&ty.into]).to_string();
                arrow(ty, &target, self.short)
            }
            FieldType::Value(_) => unreachable!("{index} is an index field"),
        }
    }

    fn write_read(
        &self,
        f: &mut Formatter<'_>,
        frame: &Scheduled,
        parts: &[ReadPart],
        cuts: Option<&Cuts>,
    ) -> fmt::Result {
        let start = format!(" {} = read ", self.top(frame));
        let top = bracket(
            frame
                .top()
                .iter()
                .map(|top| self.id(&top.dimension))
                .collect(),
        );
        let parts = parts.iter().map(|part| {
            let nested = part.nested.iter().map(|(role, places)| match places {
                Places::Every(_) => self.id(&part.frame.roles()[role]),
                Places::At { frame, field, .. } => {
                    let nested = &frame.field(field).expect("it was found").nested;
                    let nested = nested.iter().map(|(_, over)| self.id(over));
                    let at = nested_bracket(nested.collect());
                    format!("{}.{}[]{at}", self.frame(frame), Written(field))
                }
            });
            let nested = nested_bracket(nested.collect());
            format!(
                "{} {{{}}}{top}{nested}",
                stored_name(&part.frame),
                listed(&part.fields)
            )
        });
        let mut parts: Vec<String> = parts.collect();
        if let Some(Cuts { by, at }) = cuts {
            let ty = |name| frame.field(name).and_then(|field| field.value_type());
            let at = at.iter().map(|at| {
                let values = by.iter().zip(at);
                let values = values
                    .map(|(name, value)| literal(ty(name).expect("a key is of values"), value));
                tuple(values.collect())
            });
            let at: Vec<String> = at.collect();
            let last = parts.last_mut().expect("a read has a part");
            *last = format!("{last}  cut by {} at [{}]", listed(by), at.join(", "));
        }
        let indent = self.frame(frame).chars().count() + start.chars().count();
        let is_short = indent + parts.join(", ").len() < LINE;
        let between = match is_short {
            true => ", ".to_string(),
            false => format!(",\n{:indent$}", ""),
        };
        write!(f, "{start}{}", parts.join(&between))
    }

    fn write_strips(
        &self,
        f: &mut Formatter<'_>,
        frame: &Scheduled,
        read: &ReadStrips,
    ) -> fmt::Result {
        write!(f, " {}", self.top(frame))?;
        let fields = read.fields.iter().map(|name| {
            let field = frame.field(name).expect("it was found");
            let ty = field.value_type().expect("what is stored are values");
            let nested = field.nested.iter().map(|(role, over)| {
                let written = self.role(role, over);
                match frame.sparse(role) {
                    None => written,
                    Some(coord) => {
                        let written = self.stored_as(written, encoding_of(coord, over));
                        format!("{SPARSE} {written}")
                    }
                }
            });
            let nested = nested_bracket(nested.collect());
            let mut written = format!("{}{nested}", Written(name));
            if let Stored::Constant(value) = &field.stored {
                written = format!("{written} = {}", literal(ty, value));
            }
            match read.fill(name) {
                Some(value) => format!("{written} fill {}", fill(ty, value)),
                None => written,
            }
        });
        let fields: Vec<String> = fields.collect();
        write!(
            f,
            " = read {} {{{}}}",
            stored_name(&read.frame),
            fields.join(", ")
        )?;
        if !read.cuts.is_empty() {
            let cuts: Vec<String> = read.cuts.iter().map(usize::to_string).collect();
            let strips = self.id(&frame.top()[0].dimension);
            write!(f, "  cut by {strips} at [{}]", cuts.join(", "))?;
        }
        Ok(())
    }
}

fn source_of(from: &SourceId) -> String {
    source(from)
}

/// `mt@1.E`
fn stored_name(frame: &super::Frame) -> String {
    let FrameKind::Read {
        source: from, name, ..
    } = frame.kind()
    else {
        unreachable!("only stored frames are read")
    };
    format!("{}.{}", source_of(from), Written(name))
}

/// One thing, or several in brackets.
fn tuple(items: Vec<String>) -> String {
    match &items[..] {
        [only] => only.clone(),
        _ => format!("({})", items.join(", ")),
    }
}

fn write_header(
    f: &mut Formatter<'_>,
    name: &str,
    between: &str,
    lines: Vec<(String, String)>,
) -> fmt::Result {
    let width = lines.iter().map(|(id, _)| id.chars().count()).max();
    let Some(width) = width else { return Ok(()) };
    writeln!(f, "{name}:")?;
    for (id, line) in lines {
        writeln!(f, "  {id:width$} {between} {line}")?;
    }
    Ok(())
}

/// A statement, with what the text calls its variables.
struct WrittenStatement<'a> {
    names: &'a Names<'a>,
    frame: &'a Scheduled,
    statement: &'a ScheduledStatement,
    uses: Vars<'a>,
    vars: HashMap<&'a Name, String>,
}

impl<'a> WrittenStatement<'a> {
    fn new(
        names: &'a Names<'a>,
        frame: &'a Scheduled,
        statement: &'a ScheduledStatement,
    ) -> WrittenStatement<'a> {
        let inputs = Reads::new(statement).inputs;
        let uses = Vars::new(statement, &inputs);
        let mut order: Vec<&Name> = Vec::new();
        let mut add = |var: &'a Name| {
            if !order.contains(&var) {
                order.push(var);
            }
        };
        for (_, target) in &statement.top {
            match target {
                Target::Var(var) => add(var),
                Target::Flat { block, place } => [block, place].into_iter().for_each(&mut add),
                Target::Group(_) | Target::Through(_) => {}
            }
        }
        let nested = statement.outputs.iter().flat_map(|output| &output.nested);
        nested.for_each(|(_, var)| add(var));
        for input in &statement.inputs {
            let nested = input.frame.fields().iter().flat_map(|field| &field.nested);
            let top = input.frame.top().iter().map(|top| &top.role);
            for role in top.chain(nested.map(|(role, _)| role)) {
                if let Some(ScheduledSubscript::Var(var)) = input.at.get(role) {
                    add(var);
                }
            }
        }

        // A variable over blocks or over places in one is called what they are. Another has the first letter
        // of its dimension's label, and the number that the dimension has.
        let blocks: HashSet<&Dimension> = names
            .grids
            .iter()
            .filter_map(|(places, _)| Some(places.grid()?.blocks()))
            .collect();
        let natural = |var: &Name| -> (String, String) {
            let over = statement.dimension(var).expect("the type checker found it");
            let id = &names.dimensions[over];
            if over.grid().is_some() || blocks.contains(over) {
                let base = id.trim_end_matches(|c: char| c.is_ascii_digit());
                return (base.to_string(), id.to_string());
            }
            let letter = letter(over.label(), over.domain().is_some());
            let number = id.strip_prefix(&**over.label()).unwrap_or_default();
            (letter.clone(), format!("{letter}{number}"))
        };
        let naturals: HashSet<String> = order.iter().map(|var| natural(var).1).collect();
        let mut taken: HashSet<String> = HashSet::new();
        let mut vars = HashMap::new();
        for var in order {
            let (letter, mut name) = natural(var);
            if taken.contains(&name) {
                let mut numbered = (2..).map(|i| format!("{letter}{i}"));
                let is_free = |name: &String| !taken.contains(name) && !naturals.contains(name);
                name = numbered.find(is_free).expect("there is no last");
            }
            taken.insert(name.clone());
            vars.insert(var, Written(&name).to_string());
        }
        WrittenStatement {
            names,
            frame,
            statement,
            uses,
            vars,
        }
    }

    fn write(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let outputs = &self.statement.outputs;
        let mut from = 0;
        if let Some(base) = &self.statement.extends {
            let base = &self.statement.input(base).expect("it was found").frame;
            write!(f, " = {} + ", self.names.frame(base))?;
        } else if let Some(Copied {
            input,
            count,
            first,
        }) = Copied::new(self.statement)
        {
            let nested = outputs[0].nested.iter().map(|(role, var)| {
                let over = self.statement.dimension(var).expect("it was found");
                let numbered = self.frame.numbered(role);
                let numbered = numbered.and_then(|coord| encoding_of(coord, over));
                self.names.stored_as(self.names.role(role, over), numbered)
            });
            let nested = nested_bracket(nested.collect());
            let fields = listed(outputs[..count].iter().map(|output| &output.name));
            let at = self.subscripts(input, Some(&first.field));
            let of = self.names.frame(&input.frame);
            write!(
                f,
                " {}{nested} = {of}.{{{fields}}}{at}",
                self.names.top(self.frame)
            )?;
            from = count;
        } else {
            write!(f, " {} = ", self.names.top(self.frame))?;
        }
        if from > 0 && from < outputs.len() {
            f.write_str(" + ")?;
        }
        if from == 0 || from < outputs.len() {
            // How a role is numbered is said once: by the frame that this one extends, or in the header.
            let base = self.statement.extends.iter();
            let base = base.map(|base| &self.statement.input(base).expect("it was found").frame);
            let mut told: Vec<&Name> = base.flat_map(Scheduled::numbered_roles).collect();
            if from > 0 {
                told.extend(outputs[0].nested.iter().map(|(role, _)| role));
            }
            let branches = outputs.iter().map(|output| output.body.branches()).max();
            let branches = (0..branches.unwrap_or(1)).map(|branch| {
                let lines = outputs[from..].iter();
                let lines = lines.filter(|output| branch < output.body.branches());
                let lines = lines.map(|output| self.line(output, branch, &told));
                match outputs.is_empty() {
                    true => vec![self.place()],
                    false => lines.collect(),
                }
            });
            block(f, &branches.collect::<Vec<_>>())?;
        }
        if let Some(sizes) = self.frame.boxes() {
            let sizes = sizes
                .iter()
                .map(|(var, size)| (Name::from(&*self.vars[var]), *size));
            write!(f, " boxes ({})", boxes(&sizes.collect::<Vec<_>>()))?;
        }
        Ok(())
    }

    /// The first bracket of a line, which says to which row a value goes.
    fn to(&self, is_named: bool) -> String {
        let top = self.statement.top.iter().map(|(role, target)| {
            let at = match target {
                Target::Var(var) => self.vars[var].clone(),
                Target::Through(index) => self.read(index),
                Target::Flat { block, place } => {
                    format!("({}, {})", self.vars[block], self.vars[place])
                }
                Target::Group(key) => {
                    let (names, reads): (Vec<_>, Vec<_>) =
                        key.iter().map(|(name, read)| (name, read)).unzip();
                    self.asked(&names, &reads)
                }
            };
            subscript(role, &at, is_named)
        });
        bracket(top.collect())
    }

    /// `gene = F.gene[r]`, or `(contig, pos) = (F.contig[r], F.pos[r])`.
    fn asked(&self, names: &[&Name], reads: &[&FieldRef]) -> String {
        let names = names.iter().map(|name| Written(name).to_string());
        let reads = reads.iter().map(|read| self.read(read));
        format!("{} = {}", tuple(names.collect()), tuple(reads.collect()))
    }

    /// Where an input is read: the first bracket, and the second one of a field.
    fn subscripts(&self, input: &ScheduledInput, field: Option<&Name>) -> String {
        let is_named = is_repeated(&input.frame, field);
        let place = |role: &Name| {
            let at = match &input.at[role] {
                ScheduledSubscript::Var(var) => self.vars[var].clone(),
                ScheduledSubscript::Through(index) => self.read(index),
                ScheduledSubscript::Lookup(Lookup { at, key }) => {
                    let names: Vec<_> = key.iter().map(|key| &key.field).collect();
                    self.asked(&names, &at.iter().collect::<Vec<_>>())
                }
            };
            subscript(role, &at, is_named)
        };
        let top = input.frame.top().iter().map(|top| place(&top.role));
        let nested = field.map_or(&[][..], |field| {
            &input.frame.field(field).expect("it was found").nested
        });
        let nested = nested.iter().map(|(role, _)| place(role));
        format!(
            "{}{}",
            bracket(top.collect()),
            nested_bracket(nested.collect())
        )
    }

    /// A read that may find nothing says so.
    fn read(&self, field: &FieldRef) -> String {
        let input = self.statement.input(&field.input).expect("it was found");
        let at = self.subscripts(input, Some(&field.field));
        let read = format!(
            "{}.{}{at}",
            self.names.frame(&input.frame),
            Written(&field.field)
        );
        match input.lookup() {
            Some(_) => format!("({read} else NA)"),
            None => match input.frame.fill(&field.field) {
                Some(value) if self.frame.is_optional(&input.name) => {
                    let ty = input
                        .frame
                        .field(&field.field)
                        .and_then(|field| field.value_type());
                    let ty = ty.expect("what has a fill is a value");
                    format!("({read} else {})", fill(ty, value))
                }
                _ => read,
            },
        }
    }

    fn expr(&self, expr: &TypedExpr) -> String {
        let field = |f: &mut Formatter<'_>, field: &FieldRef| f.write_str(&self.read(field));
        from_fn(|f| expr.write(f, &field)).to_string()
    }

    /// Where a statement without outputs writes.
    fn place(&self) -> String {
        let unread = self.statement.vars.iter().map(|(var, _)| var);
        let unread = unread.filter(|var| !self.uses.read.contains(var));
        let to = self.to(is_repeated(self.frame, None));
        format!("{to}{}", self.listed("for", unread.collect()))
    }

    /// The variables that are after `over` or `for`, and what lists them: `  over r, c in F.GT[r][c]`.
    fn listed(&self, word: &str, mut vars: Vec<&'a Name>) -> String {
        vars.sort_by_key(|var| &self.vars[var]);
        if vars.is_empty() {
            return String::new();
        }
        let names: Vec<&str> = vars.iter().map(|var| &*self.vars[var]).collect();
        // Then the variable is over its rows.
        let is_bare = |input: &ScheduledInput| match (input.frame.top(), &vars[..]) {
            ([top], [var]) => input.var(&top.role) == Some(var),
            _ => false,
        };
        let listing =
            self.uses
                .listing(vars.clone())
                .into_iter()
                .map(|Listing { input, field }| {
                    let frame = self.names.frame(&input.frame);
                    match field {
                        None if is_bare(input) => frame,
                        None => format!("{frame}{}", self.subscripts(input, None)),
                        Some(field) => format!(
                            "{frame}.{}{}",
                            Written(field),
                            self.subscripts(input, Some(field))
                        ),
                    }
                });
        let listing: Vec<String> = listing.collect();
        format!("  {word} {} in {}", names.join(", "), listing.join(", "))
    }

    /// What one output gets from one branch. How these roles are numbered is known.
    fn line(&self, output: &'a ScheduledOutput, branch: usize, told: &[&Name]) -> String {
        // This is where the roles of the second bracket are made, so one that is not the label is named too.
        let is_named = is_repeated(self.frame, Some(&output.name));
        let nested = output.nested.iter().map(|(role, var)| {
            let over = self.statement.dimension(var).expect("it was found");
            let written = subscript(role, &self.vars[var], is_named || role != over.label());
            let numbered = self.frame.numbered(role);
            let numbered = numbered.filter(|_| !told.contains(&role));
            match self.frame.sparse(role) {
                None => {
                    let numbered = numbered.and_then(|coord| encoding_of(coord, over));
                    self.names.stored_as(written, numbered)
                }
                Some(coord) => {
                    let written = self.names.stored_as(written, encoding_of(coord, over));
                    format!("{SPARSE} {written}")
                }
            }
        });
        let nested = nested_bracket(nested.collect());
        let mut left = format!("{}{}{nested}", Written(&output.name), self.to(is_named));
        if let Some(FieldType::Index(_)) = self.frame.field(&output.name).map(|field| &field.ty) {
            left = format!("{left}: {}", self.names.arrow(self.frame, &output.name));
        }
        let reduced = self.uses.reduced(self.statement, output);
        let [unread, kept] = self.uses.unread(self.statement, output, branch);
        let kept = self.listed("for", kept);
        let term = match &output.body {
            ScheduledBody::Index(Subscript::Var(var)) => {
                return format!("{left} = {}{kept}", self.vars[var]);
            }
            ScheduledBody::Index(Subscript::Through(read)) => {
                return format!("{left} = {}{kept}", self.read(read));
            }
            body @ (ScheduledBody::Lookup(Lookup { at, key })
            | ScheduledBody::Interval(Lookup { at, key })) => {
                let at = tuple(at.iter().map(|read| self.read(read)).collect());
                let key = key.iter().map(|key| {
                    let input = self.statement.input(&key.input).expect("it was found");
                    format!("{}.{}", self.names.frame(&input.frame), Written(&key.field))
                });
                let matches = match body {
                    ScheduledBody::Interval(_) => ", contains",
                    _ => "",
                };
                let key = tuple(key.collect());
                let fill = self.frame.fill(&output.name).map_or("", |_| "  fill NA");
                return format!("{left} = lookup({at} in {key}{matches}){kept}{fill}");
            }
            ScheduledBody::Point(locus, genome) => {
                let genome = self.names.id(genome);
                return format!("{left} = point({} in {genome}){kept}", self.read(locus));
            }
            body => &body.terms()[branch],
        };
        let args: Vec<String> = term.args.iter().map(|arg| self.expr(arg)).collect();
        let args = args.join(", ");
        let value = match &output.aggregator {
            Some(aggregator) => format!("<- {}({args})", Written(aggregator)),
            None => format!("= {args}"),
        };
        // The order of those that are read matters to some aggregators.
        let is_in_order = reduced.len() > 1 && is_ordered(output.aggregator.as_ref(), term);
        let over = match (is_in_order, unread.is_empty()) {
            (true, true) => {
                let reduced: Vec<&str> = reduced.iter().map(|var| &*self.vars[var]).collect();
                format!("  over {}", reduced.join(", "))
            }
            (true, false) => {
                let listed = self.listed("over", unread);
                let (_, frames) = listed.split_once(" in ").expect("something lists them");
                let reduced: Vec<&str> = reduced.iter().map(|var| &*self.vars[var]).collect();
                format!("  over {} in {frames}", reduced.join(", "))
            }
            (false, _) => self.listed("over", unread),
        };
        let weight = term.weight.as_ref().map(|weight| {
            let word = if *weight.ty() == HailType::Bool {
                "where"
            } else {
                "weight"
            };
            format!("  {word} {}", self.expr(weight))
        });
        let measure = term
            .measure
            .as_ref()
            .map(|Measure::BasePairs(var)| format!("  weight {BASE_PAIRS}({})", self.vars[var]));
        let fill = self.frame.fill(&output.name).map(|value| {
            let field = self.frame.field(&output.name).expect("it was found");
            format!(
                "  fill {}",
                fill(field.value_type().expect("it was combined"), value)
            )
        });
        let [weight, measure, fill] = [weight, measure, fill].map(Option::unwrap_or_default);
        format!("{left} {value}{over}{kept}{weight}{measure}{fill}")
    }
}
