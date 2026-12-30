//! Printing unscheduled frames, in the notation that [`parse`](super::parse) reads.
//!
//! An action prints its stored and continuous dimensions, then one frame after another. Names, the order
//! of the frames and the order of their dimensions follow from what the action computes, and not from
//! what its variables and inputs are called. So an action that was read back prints as the same text.
//!
//! `{action:#}` writes the facts of an index field into its arrow: `>=> col` for `-> col (1:1, ord)`.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Formatter, from_fn};

use super::header::{after_needed, only_over};
use super::parse::BASE_PAIRS;
use super::{
    Action, Body, Branch, Cell, Dimension, DimensionKind, FieldType, Frame, FrameKind, Header,
    IndexType, Input, Key, Match, Measure, Parents, Place, SourceId, Statement, Subscript, Term,
};
use crate::aggregators;
use crate::expr::{FieldRef, TypedExpr, TypedKind};
use crate::text::{Written, in_identifier, listed};
use crate::types::{HailType, Name};

/// Words that a line starts with or that follow `=`, so no frame is called one.
pub(super) const FRAME_WORDS: [&str; 12] = [
    "read", "filter", "sort", "group", "elements", "lookup", "points", "numbers", "collect",
    "write", "dims", "grids",
];

/// Words that say what a dimension is, so no dimension is called one.
pub(super) const DIMENSION_WORDS: [&str; 7] = [
    "key",
    "unkeyed",
    "range",
    "continuous",
    "kept",
    "run",
    "grids",
];

/// What an arrow has before it if it is of a call that holds coordinates, and not of an index field.
pub(super) const CALL: &str = "call";

/// The longest line that a block is put on.
pub(super) const LINE: usize = 100;

impl fmt::Display for Action {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let names = Names::new(self, f.alternate());
        names.write_dimensions(f)?;
        let mut frames = names.frames.iter().peekable();
        while let Some(frame) = frames.next() {
            // The groups of a frame, and that frame with an index field into them, are one line.
            let members = frames.next_if(|next| are_members(next, frame));
            names.write_frame(f, frame, members.copied())?;
        }
        let Action::Collect(frame) = self;
        writeln!(f, "collect {}", Written(&names.of[frame]))
    }
}

/// A frame alone prints as its roles and fields, `[col: sample] {s, pop}`.
impl fmt::Display for Frame {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let roles = self.roles().iter().map(|(role, dimension)| {
            let label = Written(dimension.label());
            match role == dimension.label() {
                true => label.to_string(),
                false => format!("{}: {label}", Written(role)),
            }
        });
        let roles = roles.collect::<Vec<_>>().join(", ");
        write!(f, "[{roles}] {{{}}}", field_names(self))
    }
}

fn field_names(frame: &Frame) -> String {
    listed(frame.fields().map(|(name, _)| name))
}

fn are_members(frame: &Frame, groups: &Frame) -> bool {
    let (
        FrameKind::Lookup {
            of,
            at,
            into,
            matches: Match::Group,
            ..
        },
        FrameKind::Group { of: grouped, by },
    ) = (frame.kind(), groups.kind())
    else {
        return false;
    };
    into == groups && of == grouped && at == by
}

/// The dimension that the elements of an array are over, and the frame that has the array.
fn elements(frame: &Frame) -> Option<(&Dimension, &Frame)> {
    let FrameKind::Elements { of, .. } = frame.kind() else {
        return None;
    };
    let mut roles = frame.roles().iter();
    let (_, new) = roles.find(|(role, _)| !of.roles().contains_key(*role))?;
    Some((new, of))
}

/// Whether a place is the only role of a header that is over a dimension, so that it needs no words.
pub(super) fn is_only(header: &Header, place: &Place, over: &Dimension) -> bool {
    matches!(place, Place::Var(role) if only_over(&header.roles, over) == Some(role))
}

/// What the points of a dimension with this label are called.
pub(super) fn capitalized(label: &str) -> Name {
    let mut chars = label.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars).collect::<String>().into()
}

/// How a dimension's coordinates are told apart, as after `row :`.
pub(super) fn signature(kind: &DimensionKind) -> String {
    match kind {
        DimensionKind::Discrete { key: Key::None, .. } => "unkeyed".into(),
        DimensionKind::Discrete {
            key: Key::Range, ..
        } => "range".into(),
        DimensionKind::Discrete {
            key: Key::Fields(key),
            ties,
        } => {
            format!("key{}({})", if *ties { "*" } else { "" }, listed(key))
        }
        DimensionKind::Continuous { domain } => {
            format!(
                "continuous({}, 1..{})",
                Written(&domain.contig),
                domain.length
            )
        }
    }
}

/// The parents of a ragged dimension, as after `allele : range`: ` in row` or ` in (row, col)`.
pub(super) fn in_parents(parents: &[String]) -> String {
    match parents {
        [] => String::new(),
        [only] => format!(" in {only}"),
        _ => format!(" in ({})", parents.join(", ")),
    }
}

/// The source of a read. A version may start with a digit.
pub(super) fn source(source: &SourceId) -> String {
    let path = Written(&source.path);
    let version = &source.version;
    match version.chars().all(in_identifier) {
        _ if version.is_empty() => path.to_string(),
        true => format!("{path}@{version}"),
        false => format!("{path}@{}", Written(version)),
    }
}

/// The facts of an index field, in the order they are written in, after whether it is never `NA`.
pub(super) fn facts(ty: &IndexType) -> [(&'static str, bool); 3] {
    [
        ("1:1", ty.one_to_one),
        ("onto", ty.onto),
        ("ord", ty.keeps_order),
    ]
}

/// A name that is first in parentheses after a dimension, where the facts of an index field can be too.
fn unlike_fact(name: &str) -> String {
    match name {
        "onto" | "ord" => format!("`{name}`"),
        _ => Written(name).to_string(),
    }
}

/// What is known of an index field, and where it points: `-> col (1:1, ord)`. The target is as it is written.
pub(super) fn arrow(ty: &IndexType, target: &str, short: bool) -> String {
    let na = if ty.never_na { "" } else { "?" };
    if short {
        let first = if ty.one_to_one { ">" } else { "" };
        let line = if ty.keeps_order { "=" } else { "-" };
        let last = if ty.onto { ">>" } else { ">" };
        return format!("{first}{line}{last}{na} {target}");
    }
    let facts = facts(ty).into_iter().filter(|(_, holds)| *holds);
    let facts: Vec<&str> = facts.map(|(fact, _)| fact).collect();
    match facts.is_empty() {
        true => format!("->{na} {target}"),
        false => format!("->{na} {target} ({})", facts.join(", ")),
    }
}

/// `base`, or with the first number after it that makes a name that is not taken.
pub(super) fn numbered(base: &str, from: usize, is_free: impl Fn(&str) -> bool) -> Name {
    let mut names = (from..).map(|i| format!("{base}{i}"));
    match is_free(base) {
        true => base.into(),
        false => names
            .find(|name| is_free(name))
            .expect("there is no last")
            .into(),
    }
}

/// What a variable over a dimension with this label starts with.
pub(super) fn letter(label: &str, is_continuous: bool) -> String {
    if is_continuous {
        return "p".into();
    }
    let first = label.chars().next().filter(|c| c.is_alphabetic());
    first.unwrap_or('x').to_lowercase().collect()
}

/// Lines in brackets, or one if it is short.
pub(super) fn block(f: &mut Formatter<'_>, branches: &[Vec<String>]) -> fmt::Result {
    if let [only] = &branches.concat()[..]
        && only.len() < LINE
    {
        return write!(f, "{{ {only} }}");
    }
    writeln!(f, "{{")?;
    for (i, branch) in branches.iter().enumerate() {
        // A line for each branch needs nothing between them.
        f.write_str(if i > 0 && branch.len() > 1 { "\n" } else { "" })?;
        for line in branch {
            writeln!(f, "  {line}")?;
        }
    }
    f.write_str("}")
}

/// Whether what an output gets depends on the order of several reduced variables.
pub(super) fn needs_order(branch: &Branch, aggregator: Option<&Name>, term: &Term) -> bool {
    branch.clauses.len() > 1 && is_ordered(aggregator, term)
}

/// Whether what an aggregator gives depends on the order of what it is given.
pub(super) fn is_ordered(aggregator: Option<&Name>, term: &Term) -> bool {
    let types: Vec<HailType> = term.args.iter().map(|arg| arg.ty().clone()).collect();
    let resolved = aggregator.and_then(|name| aggregators::resolve(name, &types));
    resolved.is_some_and(|resolved| !resolved.properties().commutative)
}

/// What the text calls everything.
struct Names<'a> {
    /// In the order they are printed.
    frames: Vec<&'a Frame>,
    of: HashMap<&'a Frame, Name>,
    /// Those that no frame of the action makes, in the order they are listed.
    given: Vec<&'a Dimension>,
    dimensions: HashMap<&'a Dimension, Named<'a>>,
    short: bool,
}

struct Named<'a> {
    id: Name,
    label: &'a Name,
    /// The place of the given dimension that it comes from, and then of the frame that makes it.
    order: (usize, usize),
}

/// The inputs of a branch, in the order in which the text first reads them.
struct Inputs<'a> {
    /// Those that a value is read from, or a coordinate to write to.
    read: Vec<&'a Input>,
    /// Those that are there to list the coordinates of a variable that no other one lists.
    listing: Vec<&'a Input>,
}

impl<'a> Inputs<'a> {
    fn new(statement: &'a Statement, branch: &'a Branch) -> Inputs<'a> {
        let mut read = Vec::new();
        if statement.outputs.is_empty()
            && let Some(copied) = Copied::new(statement)
        {
            return Inputs {
                read: vec![copied.input],
                listing: vec![],
            };
        }
        for to in branch.to.values() {
            add_subscript(branch, to, &mut read);
        }
        for value in &branch.values {
            match value {
                Body::Term(term) => {
                    each_field(term, &mut |field| add(branch, &field.input, &mut read))
                }
                Body::Index(subscript) => add_subscript(branch, subscript, &mut read),
            }
        }
        let unlisted = |is_reduced: bool| {
            let vars = branch.vars.iter().map(|(var, _)| var);
            let vars = vars.filter(move |var| branch.is_reduced(var) == is_reduced);
            vars.filter(|var| !read.iter().any(|input| lists(input, var)))
                .collect()
        };
        let all: Vec<&Input> = branch.inputs.iter().collect();
        let [over, kept] = listing(branch, &all, unlisted(true), unlisted(false));
        let listing = [over, kept]
            .concat()
            .into_iter()
            .map(|(input, _)| input)
            .collect();
        Inputs { read, listing }
    }

    /// All of them, with those that a subscript of one goes through.
    fn all(&self, branch: &'a Branch) -> Vec<&'a Input> {
        let mut all = self.read.clone();
        for input in &self.listing {
            add(branch, &input.name, &mut all);
        }
        all
    }
}

fn lists(input: &Input, var: &Name) -> bool {
    input
        .at
        .values()
        .any(|at| matches!(at, Subscript::Var(other) if other == var))
}

/// Inputs, each with the variables in its subscripts that are in none before it.
type Listed<'a> = Vec<(&'a Input, Vec<&'a Name>)>;

/// The inputs that are needed to list some variables: those that list a reduced one, and then those that
/// list a kept one that none of the first does. What a subscript goes through lists variables too.
fn listing<'a>(
    branch: &'a Branch,
    inputs: &[&'a Input],
    reduced: Vec<&'a Name>,
    mut kept: Vec<&'a Name>,
) -> [Listed<'a>; 2] {
    let with_its_own = |input: &Input| {
        let mut all = Vec::new();
        add(branch, &input.name, &mut all);
        all
    };
    let is_in = |input: &Input, var: &Name| {
        let mut all = with_its_own(input).into_iter();
        all.any(|input| lists(input, var))
    };
    // One that lists a variable itself, and not one that goes through it.
    let needed = |mut vars: Vec<&'a Name>| -> Listed<'a> {
        let mut needed = Vec::new();
        for input in inputs.iter().flat_map(|input| with_its_own(input)) {
            if vars.iter().any(|var| lists(input, var)) {
                let newly = vars.extract_if(.., |var| is_in(input, var)).collect();
                needed.push((input, newly));
            }
        }
        needed
    };
    let over = needed(reduced);
    kept.retain(|var| !over.iter().any(|(input, _)| is_in(input, var)));
    let kept = needed(kept);
    [over, kept]
}

fn each_field<'a>(term: &'a Term, visit: &mut dyn FnMut(&'a FieldRef)) {
    fn go<'a>(expr: &'a TypedExpr, visit: &mut dyn FnMut(&'a FieldRef)) {
        if let TypedKind::Field(field) = expr.kind() {
            visit(field);
        }
        for child in expr.kind().children() {
            go(child, visit);
        }
    }
    for expr in term.args.iter().chain(&term.weight) {
        go(expr, visit);
    }
}

/// Add an input and what its subscripts go through. Two that read the same cells are one.
fn add<'a>(branch: &'a Branch, name: &Name, inputs: &mut Vec<&'a Input>) {
    let cell = Cell::of(branch, name);
    if inputs
        .iter()
        .any(|input| Cell::of(branch, &input.name) == cell)
    {
        return;
    }
    let input = branch.input(name).expect("the type checker found it");
    inputs.push(input);
    for at in input.at.values() {
        add_subscript(branch, at, inputs);
    }
}

fn add_subscript<'a>(branch: &'a Branch, subscript: &Subscript, inputs: &mut Vec<&'a Input>) {
    if let Subscript::Through(field) = subscript {
        add(branch, &field.input, inputs);
    }
}

fn frames(action: &Action) -> Vec<&Frame> {
    fn visit<'a>(frame: &'a Frame, frames: &mut Vec<&'a Frame>) {
        if frames.contains(&frame) {
            return;
        }
        let inputs = match frame.kind() {
            FrameKind::Index(statement) => {
                let branches = statement.branches.iter();
                let inputs = branches.flat_map(|branch| Inputs::new(statement, branch).all(branch));
                inputs.map(|input| &input.frame).collect()
            }
            _ => frame.inputs(),
        };
        for input in inputs {
            visit(input, frames);
        }
        frames.push(frame);
    }
    let Action::Collect(frame) = action;
    let mut frames = Vec::new();
    visit(frame, &mut frames);
    frames
}

/// The outputs that a statement starts with which are fields of one input under their own names, all
/// read at one place.
struct Copied<'a> {
    input: &'a Input,
    count: usize,
    /// Whether they are read at the coordinates that they are written to.
    is_same_place: bool,
}

impl<'a> Copied<'a> {
    fn new(statement: &'a Statement) -> Option<Copied<'a>> {
        let [branch] = &statement.branches[..] else {
            return None;
        };
        let copied = |i: usize| {
            let (name, aggregator) = &statement.outputs[i];
            let field = match &branch.values[i] {
                Body::Term(Term { args, .. }) => match args.first()?.kind() {
                    TypedKind::Field(field) => field,
                    _ => return None,
                },
                Body::Index(Subscript::Through(field)) => field,
                Body::Index(Subscript::Var(_)) => return None,
            };
            (aggregator.is_none() && field.field == *name).then_some(&field.input)
        };
        if statement.outputs.is_empty() {
            // Any input will do that has the same coordinates.
            let input = branch.inputs.iter().find(|input| input.at == branch.to)?;
            return Some(Copied {
                input,
                count: 0,
                is_same_place: true,
            });
        }
        let input = branch.input(copied(0)?).ok()?;
        let cell = Cell::of(branch, &input.name);
        let is_there = |name: &Name| *name == input.name || Cell::of(branch, name) == cell;
        let count = (0..statement.outputs.len())
            .take_while(|i| copied(*i).is_some_and(is_there))
            .count();

        let own = |at: &Subscript| match at {
            Subscript::Var(var) => Some(var.clone()),
            Subscript::Through(_) => None,
        };
        let vars: Vec<Name> = branch.to.values().map(own).collect::<Option<_>>()?;
        if vars.iter().collect::<HashSet<_>>().len() < vars.len() {
            return None;
        }
        let is_same_place = input.at == branch.to;
        if !is_same_place {
            // Then the dimensions say which variable is written where.
            let mut read = Vec::new();
            add(branch, &input.name, &mut read);
            let over: HashSet<&Dimension> = branch.vars.iter().map(|(_, over)| over).collect();
            let is_read = |var: &Name| read.iter().any(|input| lists(input, var));
            if over.len() < branch.vars.len() || !vars.iter().all(is_read) {
                return None;
            }
        }
        Some(Copied {
            input,
            count,
            is_same_place,
        })
    }
}

impl<'a> Names<'a> {
    fn new(action: &'a Action, short: bool) -> Names<'a> {
        let frames = frames(action);
        let mut made = HashMap::new();
        for (i, frame) in frames.iter().enumerate() {
            if let FrameKind::Filter { of, .. }
            | FrameKind::Sort { of, .. }
            | FrameKind::Group { of, .. } = frame.kind()
            {
                let [new, old] = [frame, of].map(|frame| {
                    let (_, dimension) = frame
                        .only_role()
                        .expect("a constructor is given one dimension");
                    dimension
                });
                made.entry(new).or_insert((vec![old], i + 1));
            }
            if let Some((new, of)) = elements(frame) {
                made.insert(new, (of.roles().values().collect(), i + 1));
            }
        }
        // The given dimensions that one is made from, or that a stored one is under, and then itself.
        fn roots<'a>(
            dimension: &'a Dimension,
            made: &HashMap<&'a Dimension, (Vec<&'a Dimension>, usize)>,
        ) -> Vec<&'a Dimension> {
            let below = |of: &'a Dimension| roots(of, made);
            match made.get(dimension) {
                Some((of, _)) => of.iter().flat_map(|of| below(of)).collect(),
                None => {
                    let parents = dimension.parents().values().flat_map(below);
                    parents.chain([dimension]).collect()
                }
            }
        }

        // In the order in which the statements use them, and then any that none does.
        let mut given: Vec<&Dimension> = Vec::new();
        let mut add_given = |dimension: &'a Dimension| {
            for root in roots(dimension, &made) {
                if !given.contains(&root) {
                    given.push(root);
                }
            }
        };
        for frame in &frames {
            if let FrameKind::Index(statement) = frame.kind() {
                for branch in &statement.branches {
                    let (reduced, kept): (Vec<_>, Vec<_>) = branch
                        .vars
                        .iter()
                        .partition(|(var, _)| branch.is_reduced(var));
                    kept.iter()
                        .chain(&reduced)
                        .for_each(|(_, over)| add_given(over));
                }
            }
        }
        frames
            .iter()
            .flat_map(|frame| frame.roles().values())
            .for_each(add_given);

        let all = given
            .iter()
            .copied()
            .chain(frames.iter().flat_map(|frame| frame.roles().values()));
        let labels: HashSet<&Name> = all.clone().map(Dimension::label).collect();
        let mut ids: HashSet<Name> = HashSet::new();
        let mut dimensions = HashMap::new();
        for dimension in all {
            if dimensions.contains_key(dimension) {
                continue;
            }
            let label = dimension.label();
            let id = numbered(label, 1, |id| {
                let is_free = !ids.contains(id) && !DIMENSION_WORDS.contains(&id);
                is_free && (*id == **label || !labels.contains(&Name::from(id)))
            });
            ids.insert(id.clone());
            let place = |root| given.iter().position(|other| *other == root);
            let last = roots(dimension, &made).into_iter().filter_map(place).max();
            let order = (
                last.unwrap_or_default(),
                made.get(dimension).map_or(0, |(_, i)| *i),
            );
            dimensions.insert(dimension, Named { id, label, order });
        }

        let mut names = Names {
            frames,
            of: HashMap::new(),
            given,
            dimensions,
            short,
        };
        names.name_frames();
        names
    }

    /// A read has its stored name. What is made from one frame has its name with a number after it, and
    /// what is computed from several is an `F`.
    fn name_frames(&mut self) {
        let mut letters: HashMap<&Frame, Name> = HashMap::new();
        let mut taken: HashSet<Name> = HashSet::new();
        for frame in self.frames.clone() {
            let letter = match frame.kind() {
                FrameKind::Read { name, .. } => name.clone(),
                FrameKind::Points => {
                    let label = self
                        .dimension(frame.roles().values().next().expect("it has one"))
                        .label;
                    capitalized(label)
                }
                FrameKind::Elements { .. } => {
                    let (new, _) = elements(frame).expect("it makes a dimension");
                    letter(new.label(), false).to_uppercase().into()
                }
                FrameKind::Group { .. } => "G".into(),
                FrameKind::Blocks { .. } => "B".into(),
                FrameKind::Filter { of, .. }
                | FrameKind::Sort { of, .. }
                | FrameKind::Lookup { of, .. }
                | FrameKind::BlockOf { of, .. } => letters[of].clone(),
                FrameKind::Index(statement) => match Copied::new(statement) {
                    Some(copied) => letters[&copied.input.frame].clone(),
                    None => "F".into(),
                },
            };
            let name = numbered(&letter, 1, |name| {
                !taken.contains(name) && !FRAME_WORDS.contains(&name)
            });
            taken.insert(name.clone());
            letters.insert(frame, letter);
            self.of.insert(frame, name);
        }
    }

    fn dimension(&self, dimension: &Dimension) -> &Named<'a> {
        &self.dimensions[dimension]
    }

    fn write_dimensions(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.given.is_empty() {
            return Ok(());
        }
        let ids = self
            .given
            .iter()
            .map(|dimension| Written(&self.dimension(dimension).id).to_string());
        let ids: Vec<String> = ids.collect();
        let width = ids.iter().map(|id| id.chars().count()).max().unwrap_or(0);
        writeln!(f, "dims:")?;
        for (id, dimension) in ids.iter().zip(&self.given) {
            let parents = self.in_order(dimension.header()).into_iter();
            let parents = parents.map(|(_, over)| Written(&self.dimension(over).id).to_string());
            let parents = in_parents(&parents.collect::<Vec<_>>());
            writeln!(
                f,
                "  {id:width$} : {}{parents}",
                signature(dimension.kind())
            )?;
        }
        writeln!(f)
    }

    /// The roles of a frame in the order they are written in, which the frame itself has none of.
    fn roles<'b>(&self, frame: &'b Frame) -> Vec<(&'b Name, &'b Dimension)> {
        self.in_order(frame.header())
    }

    /// The order of their dimensions, but with each after those that its parents are at.
    fn in_order<'b>(&self, header: &'b Header) -> Vec<(&'b Name, &'b Dimension)> {
        let mut roles: Vec<_> = header.roles.iter().collect();
        roles.sort_by_key(|(_, dimension)| self.dimension(dimension).order);
        after_needed(roles, |(role, _), (other, _)| header.needs(role, other))
    }

    /// What a role is called where its header is written: its dimension, or its name if that is not the
    /// label of the dimension.
    fn role(&self, header: &Header, role: &Name) -> String {
        let named = self.dimension(&header.roles[role]);
        let is_label = role == named.label;
        unlike_fact(if is_label { &named.id } else { role })
    }

    /// A place in a header: a role, or an index field, as `R1.up`. It has its subscripts if one of them is not
    /// the only role over its dimension.
    fn place(&self, header: &Header, place: &Place) -> String {
        let (cell, field) = match place {
            Place::Var(role) => return self.role(header, role),
            Place::Through(cell, field) => (cell, field),
        };
        let read = format!("{}.{}", unlike_fact(&self.of[&cell.frame]), Written(field));
        let roles = self.roles(&cell.frame);
        let mut each = roles.iter();
        if each.all(|(role, over)| is_only(header, &cell.at[*role], over)) {
            return read;
        }
        let at = roles
            .iter()
            .map(|(role, _)| self.place(header, &cell.at[*role]));
        format!("{read}[{}]", at.collect::<Vec<_>>().join(", "))
    }

    /// A dimension in a header, with its parents if they are not the only roles over their dimensions:
    /// `allele(R1.up)`.
    fn under(&self, header: &Header, over: &Dimension, parents: &Parents) -> String {
        let id = Written(&self.dimension(over).id);
        let mut each = parents.iter();
        if each.all(|(name, place)| is_only(header, place, &over.parents()[name])) {
            return id.to_string();
        }
        let names = self.in_order(over.header()).into_iter();
        let parents = names.map(|(name, _)| self.place(header, &parents[name]));
        format!("{id}({})", parents.collect::<Vec<_>>().join(", "))
    }

    /// The dimensions of a frame, `[row, col1]`. A role has its name there only if it is not the label of
    /// its dimension, and a dimension that has a new key has the key.
    fn header(&self, frame: &Frame) -> String {
        let header = frame.header();
        let new = elements(frame).map(|(new, _)| new);
        let nothing = Parents::new();
        let has_new_key = matches!(
            frame.kind(),
            FrameKind::Sort { .. } | FrameKind::Group { .. }
        );
        let roles = self.roles(frame).into_iter().map(|(role, dimension)| {
            let named = self.dimension(dimension);
            // A new dimension has them after `in`.
            let known = header.under.get(role).filter(|_| new != Some(dimension));
            let parents = known.unwrap_or(&nothing);
            let mut written = self.under(header, dimension, parents);
            if role != named.label {
                written = format!("{}: {written}", Written(role));
            }
            if has_new_key || new == Some(dimension) {
                let parents = self.in_order(dimension.header()).into_iter();
                let parents = parents.map(|(role, _)| self.role(header, role));
                let parents = in_parents(&parents.collect::<Vec<_>>());
                written = format!("{written} : {}{parents}", signature(dimension.kind()));
            }
            written
        });
        format!("[{}]", roles.collect::<Vec<_>>().join(", "))
    }

    /// What is known of an index field of a frame, or `call -> allele` for a call that holds coordinates.
    fn arrow(&self, frame: &Frame, field: &Name) -> Option<String> {
        if let Some(held) = frame.held(field) {
            let target = self.under(frame.header(), &held.into, &held.under);
            return Some(format!("{CALL} -> {target}"));
        }
        let Some(FieldType::Index(ty)) = frame.field(field) else {
            return None;
        };
        let target = self.under(frame.header(), &ty.into, &frame.lands_under(field));
        Some(arrow(ty, &target, self.short))
    }

    /// The fields of a frame, each with its arrow if it has one.
    fn fields(&self, frame: &Frame) -> String {
        let lists = match frame.kind() {
            FrameKind::Read { calls, .. } => &calls[..],
            _ => &[],
        };
        let fields = frame.fields().map(|(name, _)| {
            let written = Written(name);
            let Some(arrow) = self.arrow(frame, name) else {
                return written.to_string();
            };
            match lists.iter().find(|(field, _)| field == name) {
                Some((_, lists)) => format!("{written}: {arrow} in {}", Written(&self.of[lists])),
                None => format!("{written}: {arrow}"),
            }
        });
        fields.collect::<Vec<_>>().join(", ")
    }

    /// A field that a constructor adds to those it carries.
    fn added(&self, frame: &Frame, index: &Name) -> String {
        format!(
            "{} {{+ {}: {}}}",
            self.header(frame),
            Written(index),
            self.arrow(frame, index).expect("a constructor adds one")
        )
    }

    fn write_frame(
        &self,
        f: &mut Formatter<'_>,
        frame: &Frame,
        members: Option<&Frame>,
    ) -> fmt::Result {
        let name = |frame: &Frame| Written(&self.of[frame]).to_string();
        write!(f, "{}", name(frame))?;
        let after = |by: &[Name]| match by.is_empty() {
            true => String::new(),
            false => format!(", {}", listed(by)),
        };
        match frame.kind() {
            FrameKind::Read {
                source: from, name, ..
            } => {
                let (from, name) = (source(from), Written(name));
                writeln!(
                    f,
                    " {} = read {from}.{name} {{{}}}",
                    self.header(frame),
                    self.fields(frame)
                )
            }
            FrameKind::Points => {
                let (_, dimension) = frame.only_role().expect("it has one");
                let of = Written(&self.dimension(dimension).id);
                writeln!(
                    f,
                    " {} {{{}}} = points({of})",
                    self.header(frame),
                    field_names(frame)
                )
            }
            FrameKind::Filter { of, keep, index } => {
                let (added, of) = (self.added(frame, index), name(of));
                write!(f, " {added} = filter({of}, ")?;
                keep.write(f, &|f, read| write!(f, "{}", Written(&read.field)))?;
                writeln!(f, ")")
            }
            FrameKind::Sort { of, by, index } => {
                let (added, of) = (self.added(frame, index), name(of));
                writeln!(f, " {added} = sort({of}{})", after(by))
            }
            FrameKind::Group { of, by } => {
                write!(f, " {} {{{}}}", self.header(frame), field_names(frame))?;
                if let Some(members) = members {
                    let index = members.own_index().expect("a Lookup makes one");
                    write!(f, ", {} {}", name(members), self.added(members, index))?;
                }
                writeln!(f, " = group({}{})", name(of), after(by))
            }
            FrameKind::Elements { of, field } => {
                writeln!(
                    f,
                    " {} {{{}}} = elements({}.{})",
                    self.header(frame),
                    self.fields(frame),
                    name(of),
                    Written(field)
                )
            }
            FrameKind::Lookup {
                of,
                at,
                into,
                index,
                matches,
            } => {
                let (added, of, into) = (self.added(frame, index), name(of), name(into));
                let group = match matches {
                    Match::Equal => "",
                    Match::Group => ", group",
                    Match::Contains => ", contains",
                    Match::Number => ", number",
                };
                writeln!(
                    f,
                    " {added} = lookup({of}.{{{}}} in {into}{group})",
                    listed(at)
                )
            }
            FrameKind::Blocks { of } => {
                writeln!(
                    f,
                    " {} {{{}}} = blocks({})",
                    self.header(frame),
                    field_names(frame),
                    name(of)
                )
            }
            FrameKind::BlockOf { of, into, index } => {
                let (added, of, into) = (self.added(frame, index), name(of), name(into));
                writeln!(f, " {added} = block_of({of}, {into})")
            }
            FrameKind::Index(statement) => self.write_statement(f, frame, statement),
        }
    }

    fn write_statement(
        &self,
        f: &mut Formatter<'_>,
        frame: &Frame,
        statement: &Statement,
    ) -> fmt::Result {
        let copied = Copied::new(statement);
        if !copied.as_ref().is_some_and(|copied| copied.is_same_place) {
            write!(f, " {}", self.header(frame))?;
        }
        f.write_str(" = ")?;
        let mut lines: Vec<Vec<String>> = Vec::new();
        for branch in &statement.branches {
            let written = WrittenBranch::new(self, frame, statement, branch);
            let first = copied.as_ref().map_or(0, |copied| copied.count);
            let outputs = first..statement.outputs.len();
            lines.push(match copied.is_none() && outputs.is_empty() {
                true => vec![written.place()],
                false => outputs.map(|i| written.line(i)).collect(),
            });
            if let Some(Copied {
                input,
                count,
                is_same_place,
            }) = &copied
            {
                write!(f, "{}", Written(&self.of[&input.frame]))?;
                if !is_same_place
                    || *count < input.frame.fields().count()
                    || !written.are_in_order(input, *count)
                {
                    write!(
                        f,
                        ".{{{}}}",
                        listed(statement.outputs[..*count].iter().map(|(name, _)| name))
                    )?;
                }
                if !is_same_place {
                    f.write_str(&written.subscripts(&input.frame, |role| &input.at[role]))?;
                }
                if *count == statement.outputs.len() {
                    return writeln!(f);
                }
                f.write_str(" + ")?;
            }
        }
        block(f, &lines)?;
        writeln!(f)
    }
}

/// A branch, with what the text calls its variables.
struct WrittenBranch<'a> {
    names: &'a Names<'a>,
    frame: &'a Frame,
    statement: &'a Statement,
    branch: &'a Branch,
    inputs: Inputs<'a>,
    vars: HashMap<&'a Name, String>,
    /// Whether what some output gets depends on the order of the variables.
    is_ordered: bool,
}

impl<'a> WrittenBranch<'a> {
    fn new(
        names: &'a Names<'a>,
        frame: &'a Frame,
        statement: &'a Statement,
        branch: &'a Branch,
    ) -> WrittenBranch<'a> {
        let inputs = Inputs::new(statement, branch);
        let mut outputs = statement.outputs.iter().zip(&branch.values);
        let is_ordered = outputs.any(|((_, aggregator), value)| match value {
            Body::Term(term) => needs_order(branch, aggregator.as_ref(), term),
            Body::Index(_) => false,
        });
        let mut written = WrittenBranch {
            names,
            frame,
            statement,
            branch,
            inputs,
            vars: HashMap::new(),
            is_ordered,
        };
        written.name_variables();
        written
    }

    /// A variable has the first letter of its dimension's label, or `p` for a point, and the number that
    /// the dimension has. The second one that would have a name gets another number.
    fn name_variables(&mut self) {
        let natural = |over: &Dimension| {
            let named = self.names.dimension(over);
            let letter = letter(named.label, over.domain().is_some());
            let number = named.id.strip_prefix(&**named.label).unwrap_or_default();
            (letter.clone(), format!("{letter}{number}"))
        };
        // In the order in which the text has them.
        let mut order: Vec<&Name> = Vec::new();
        let mut add = |at: &'a Subscript| {
            if let Subscript::Var(var) = at
                && !order.contains(&var)
            {
                order.push(var);
            }
        };
        for (role, _) in self.names.roles(self.frame) {
            add(&self.branch.to[role]);
        }
        for input in self.inputs.all(self.branch) {
            for (role, _) in self.names.roles(&input.frame) {
                add(&input.at[role]);
            }
        }
        let over = |var: &Name| {
            let mut vars = self.branch.vars.iter();
            natural(
                &vars
                    .find(|(other, _)| other == var)
                    .expect("the type checker found it")
                    .1,
            )
        };
        let mut taken: HashSet<String> = HashSet::new();
        let naturals: HashSet<String> = order.iter().map(|var| over(var).1).collect();
        let mut vars = HashMap::new();
        for var in order {
            let (letter, mut name) = over(var);
            if taken.contains(&name) {
                let mut numbered = (2..).map(|i| format!("{letter}{i}"));
                let is_free = |name: &String| !taken.contains(name) && !naturals.contains(name);
                name = numbered.find(is_free).expect("there is no last");
            }
            taken.insert(name.clone());
            vars.insert(var, name);
        }
        self.vars = vars;
    }

    /// Whether the first fields of a frame are the first outputs, in one order.
    fn are_in_order(&self, input: &Input, count: usize) -> bool {
        let outputs = self.statement.outputs[..count].iter().map(|(name, _)| name);
        outputs.eq(input.frame.fields().map(|(name, _)| name).take(count))
    }

    fn subscript(&self, at: &Subscript) -> String {
        match at {
            Subscript::Var(var) => self.vars[var].clone(),
            Subscript::Through(field) => self.read(field),
        }
    }

    /// Roles are named only where the frame uses a dimension twice.
    fn subscripts<'b>(&self, frame: &Frame, at: impl Fn(&Name) -> &'b Subscript) -> String {
        let over: HashSet<&Dimension> = frame.roles().values().collect();
        let is_repeated = over.len() < frame.roles().len();
        let subscripts = self.names.roles(frame).into_iter().map(|(role, _)| {
            let subscript = self.subscript(at(role));
            match is_repeated {
                true => format!("{}: {subscript}", Written(role)),
                false => subscript,
            }
        });
        format!("[{}]", subscripts.collect::<Vec<_>>().join(", "))
    }

    fn read(&self, field: &FieldRef) -> String {
        let input = self
            .branch
            .input(&field.input)
            .expect("the type checker found it");
        let at = self.subscripts(&input.frame, |role| &input.at[role]);
        format!(
            "{}.{}{at}",
            Written(&self.names.of[&input.frame]),
            Written(&field.field)
        )
    }

    fn expr(&self, expr: &TypedExpr) -> String {
        let field = |f: &mut Formatter<'_>, field: &FieldRef| f.write_str(&self.read(field));
        from_fn(|f| expr.write(f, &field)).to_string()
    }

    /// Where a branch writes, if there is no output.
    fn place(&self) -> String {
        let at = self.subscripts(self.frame, |role| &self.branch.to[role]);
        let reduced: Vec<&Name> = self.branch.clauses.iter().map(|(var, _)| var).collect();
        format!("{at}{}", self.over(&reduced, false))
    }

    /// What one output gets.
    fn line(&self, output: usize) -> String {
        let (name, aggregator) = &self.statement.outputs[output];
        let at = self.subscripts(self.frame, |role| &self.branch.to[role]);
        let left = format!("{}{at}", Written(name));
        let term = match &self.branch.values[output] {
            Body::Term(term) => term,
            Body::Index(subscript) => {
                let lists = self.over(&[], false);
                return format!(
                    "{left}: {} = {}{lists}",
                    self.names.arrow(self.frame, name).expect("an index field"),
                    self.subscript(subscript)
                );
            }
        };
        let holds = self.names.arrow(self.frame, name);
        let holds = holds.map_or_else(String::new, |arrow| format!(": {arrow}"));
        let args: Vec<String> = term.args.iter().map(|arg| self.expr(arg)).collect();
        let args = args.join(", ");
        let value = match aggregator {
            Some(aggregator) => format!("<- {}({args})", Written(aggregator)),
            None => format!("= {args}"),
        };

        let mut read = Vec::new();
        each_field(term, &mut |field| add(self.branch, &field.input, &mut read));
        let is_read = |var: &Name| read.iter().any(|input| lists(input, var));
        let reduced = self.branch.clauses.iter().map(|(var, _)| var);
        let unread: Vec<&Name> = reduced.filter(|var| !is_read(var)).collect();
        let over = self.over(&unread, needs_order(self.branch, aggregator.as_ref(), term));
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
        let [weight, measure] = [weight, measure].map(Option::unwrap_or_default);
        format!("{left}{holds} {value}{over}{weight}{measure}")
    }

    /// Which variables a line reduces, if its value does not say so, and the frames that list the
    /// coordinates of those it does not read: `  over r, c in C[c]`. A variable that is kept is there after
    /// `for`, if no line of the branch reads it.
    fn over(&self, unread: &[&'a Name], all: bool) -> String {
        let vars = self.branch.vars.iter().map(|(var, _)| var);
        let (reduced, kept): (Vec<_>, Vec<_>) = vars.partition(|var| self.branch.is_reduced(var));
        let mut kept = kept;
        kept.retain(|var| !self.inputs.read.iter().any(|input| lists(input, var)));
        let inputs = [&self.inputs.read[..], &self.inputs.listing[..]].concat();
        // In the order of their dimensions, or in their own if a line of the branch depends on it.
        let place = |var: &Name| {
            let mut vars = self.branch.vars.iter();
            let (place, over) = vars
                .by_ref()
                .enumerate()
                .find(|(_, (other, _))| other == var)
                .map(|(i, (_, over))| (i, over))
                .expect("the type checker found it");
            let order = match self.is_ordered {
                true => (place, 0),
                false => self.names.dimension(over).order,
            };
            (order, self.vars[var].clone())
        };
        let mut text = String::new();
        let listed = listing(self.branch, &inputs, unread.to_vec(), kept);
        for (word, listed) in ["over", "for"].into_iter().zip(listed) {
            let mut vars: Vec<&Name> = match all && word == "over" {
                true => reduced.clone(),
                false => listed
                    .iter()
                    .flat_map(|(_, vars)| vars.iter().copied())
                    .collect(),
            };
            vars.sort_by_key(|var| place(var));
            vars = after_needed(vars, |var, other| {
                let parents = self.branch.parents(&Subscript::Var((*var).clone()));
                parents.values().any(|parent| parent.vars().contains(other))
            });
            if vars.is_empty() {
                continue;
            }
            let frames = listed.iter().map(|(input, _)| {
                let frame = Written(&self.names.of[&input.frame]);
                match input.at.values().eq([&Subscript::Var(vars[0].clone())]) && vars.len() == 1 {
                    true => frame.to_string(),
                    false => {
                        let at = self.subscripts(&input.frame, |role| &input.at[role]);
                        format!("{frame}{at}")
                    }
                }
            });
            let frames: Vec<String> = frames.collect();
            let vars: Vec<&str> = vars.into_iter().map(|var| &*self.vars[var]).collect();
            text = format!("{text}  {word} {}", vars.join(", "));
            if !frames.is_empty() {
                text = format!("{text} in {}", frames.join(", "));
            }
        }
        text
    }
}
