//! Reading unscheduled frames back from what [`print`](super::print) writes.
//!
//! Every frame is built by its type-checked constructor. What the text says beyond what that needs, such as
//! the key of a dimension or the facts of an index field, has to be what the type checker finds.
//!
//! Not built yet: the forms that [`frames`](super) does not have, which are errors that name them.

use std::collections::{BTreeMap, HashMap};

use super::header::{after_needed, only_over};
use super::print::{CALL, DIMENSION_WORDS, facts, is_only, needs_order, signature};
use super::{
    Action, Body, Branch, Cell, Clause, Dimension, DimensionKind, Domain, FieldType, Frame,
    FrameError, FrameKind, Header, IndexType, Input, Key, Match, Measure, Parents, Place, SourceId,
    Statement, Subscript, THIS, Term,
};
use crate::expr::{Expr, FieldRef, parse as parse_expr};
use crate::text::{Cursor, ParseError, in_identifier};
use crate::types::{Name, unused_name};

type Result<T> = std::result::Result<T, ParseError>;

impl Action {
    /// The action that a text says, which reads some of these stored frames.
    pub fn parse(text: &str, stored: &[Frame]) -> Result<Action> {
        Parser::new(text, stored.to_vec()).action()
    }
}

/// What a text has said so far. `F` is a frame that it has.
pub(super) struct Parser<'a, F> {
    pub text: Cursor<'a>,
    pub stored: Vec<Frame>,
    /// The dimensions that the text starts with.
    given: Vec<Given<'a>>,
    dimensions: HashMap<Name, Known>,
    pub frames: HashMap<Name, F>,
    /// How many dimensions were made.
    made: usize,
}

struct Given<'a> {
    id: Name,
    kind: DimensionKind,
    /// The dimensions that it is under, if it is ragged.
    parents: Vec<(Cursor<'a>, Name)>,
    at: Cursor<'a>,
}

/// A dimension, and its place among all of them: that of the given one it comes from, and then when it
/// was made.
#[derive(Clone)]
pub(super) struct Known {
    pub dimension: Dimension,
    order: (usize, usize),
    /// What the dimension calls its parents, in the order in which the text has them.
    parents: Vec<Name>,
}

#[derive(Clone)]
struct Built {
    frame: Frame,
    /// In the order in which the text subscripts them.
    roles: Vec<Name>,
}

/// What is written of a frame to the left of `=`.
struct Left<'a> {
    at: Cursor<'a>,
    name: Name,
    header: Option<Vec<Slot<'a>>>,
    fields: Option<Fields<'a>>,
}

/// One dimension of a frame: `[row1]`, `[role: row1]`, `[row1 : key(gene)]`, `[allele : range in row]` or
/// `[allele(R1.up)]`.
#[derive(Clone)]
struct Slot<'a> {
    at: Cursor<'a>,
    role: Option<Name>,
    id: Name,
    /// Where its parents are, if the header says so.
    under: Option<Vec<Spot<'a>>>,
    kind: Option<DimensionKind>,
    /// The roles that a ragged one is under, after `in`.
    parents: Vec<(Cursor<'a>, Name)>,
}

/// A place in a header: a role, or an index field, as `R1.up` or `R1.up[row1]`.
#[derive(Clone)]
struct Spot<'a> {
    at: Cursor<'a>,
    name: Name,
    field: Option<(Name, Option<Vec<Spot<'a>>>)>,
}

/// `{a, b}`, or `{+ up: -> col (1:1, ord)}` for one more than the given frame has.
struct Fields<'a> {
    are_added: bool,
    fields: Vec<(Name, Option<Arrow<'a>>)>,
}

/// What is said of an index field, or of a call that holds coordinates.
pub(super) struct Arrow<'a> {
    pub at: Cursor<'a>,
    is_call: bool,
    into: Name,
    /// Where the parents of what it points to are, if it says so.
    under: Option<Vec<Spot<'a>>>,
    never_na: bool,
    /// In the order of [`facts`].
    facts: [bool; 3],
}

/// The branch of a statement that is being read.
#[derive(Default)]
struct Draft<'a> {
    vars: Vec<(Name, Dimension)>,
    inputs: Vec<Input>,
    to: Option<BTreeMap<Name, Subscript>>,
    names: Vec<Name>,
    values: Vec<Body<Expr>>,
    /// The variables that a line has after `over`.
    over: Vec<(Cursor<'a>, Vec<Name>)>,
}

/// What the measure of base pairs is called.
pub(super) const BASE_PAIRS: &str = "bp";

/// `weight bp(p)`, or `None` if it is another weight.
pub(super) fn measure(text: &mut Cursor<'_>) -> Result<Option<Measure>> {
    text.eat_word("weight");
    if !text.eat_word(BASE_PAIRS) || !text.eat("(") {
        return Ok(None);
    }
    let var = text.name()?;
    text.expect(")")?;
    Ok(Some(Measure::BasePairs(var)))
}

/// A name without the digits at its end.
pub(super) fn without_number(id: &str) -> &str {
    id.trim_end_matches(|c: char| c.is_ascii_digit())
}

pub(super) fn same_kind(a: &DimensionKind, b: &DimensionKind) -> bool {
    signature(a) == signature(b)
}

/// Whether `path@version` is this dataset. Any version is if there is none.
pub(super) fn is_source(source: &SourceId, path: &Name, version: Option<&Name>) -> bool {
    source.path == *path && version.is_none_or(|version| source.version == *version)
}

impl<'a, F: Clone> Parser<'a, F> {
    pub fn new(text: &'a str, stored: Vec<Frame>) -> Parser<'a, F> {
        Parser {
            text: Cursor::new(text),
            stored,
            given: vec![],
            dimensions: HashMap::new(),
            frames: HashMap::new(),
            made: 0,
        }
    }

    /// The dimensions that a text starts with.
    pub fn all_given(&mut self) -> Result<()> {
        if self.text.word() == "dims" && self.text.is_name_before(":") {
            self.text.eat_word("dims");
            self.text.expect(":")?;
            while self.text.is_name_before(":") && self.text.word() != "grids" {
                self.given()?;
            }
        }
        Ok(())
    }

    /// Whether every dimension that the text starts with is one that a frame has.
    pub fn check_given(&self) -> Result<()> {
        let unread = |given: &&Given| !self.dimensions.contains_key(&given.id);
        match self.given.iter().find(unread) {
            None => Ok(()),
            Some(given) => given
                .at
                .error(format!("no frame has the dimension {}", given.id)),
        }
    }

    /// `mt@1`. A text can leave the version out.
    pub fn source(&mut self) -> Result<(Name, Option<Name>)> {
        let path = self.text.name()?;
        if !self.text.eat("@") {
            return Ok((path, None));
        }
        let rest = self.text.rest();
        let end = rest.find(|c| !in_identifier(c)).unwrap_or(rest.len());
        let version = if end == 0 {
            self.text.name()?
        } else {
            rest[..end].into()
        };
        self.text.pass(end);
        Ok((path, Some(version)))
    }

    /// The stored frame that `mt@1.E` names.
    pub fn stored_frame(&mut self) -> Result<Frame> {
        let at = self.text;
        let (path, version) = self.source()?;
        self.text.expect(".")?;
        let name = self.text.name()?;
        let is_it = |frame: &&Frame| match frame.kind() {
            FrameKind::Read {
                source,
                name: stored,
                ..
            } => is_source(source, &path, version.as_ref()) && *stored == name,
            _ => false,
        };
        match self.stored.iter().find(is_it) {
            Some(frame) => Ok(frame.clone()),
            None => at.error(format!("no stored frame {name} of {path} is known")),
        }
    }

    /// The role of a stored frame that a text calls `[row]` or `[role: row]`, and its dimension.
    pub fn stored_role(
        &self,
        at: Cursor,
        stored: &Frame,
        role: Option<&Name>,
        id: &Name,
    ) -> Result<(Name, Dimension)> {
        let found = match role {
            Some(role) => stored.roles().get_key_value(role),
            None => {
                let is_labelled = |id: &str| {
                    let role = stored.roles().get_key_value(id);
                    role.filter(|(role, over)| *role == over.label())
                };
                is_labelled(id).or_else(|| is_labelled(without_number(id)))
            }
        };
        let found = found.or_else(|| {
            // It has the label of another dimension that is continuous and has the same points.
            let known = &self.dimensions.get(id)?.dimension;
            stored.roles().iter().find(|(_, over)| *over == known)
        });
        match (found, stored.kind()) {
            (Some((role, dimension)), _) => Ok((role.clone(), dimension.clone())),
            (None, FrameKind::Read { name, .. }) => {
                at.error(format!("{name} has no dimension {id}"))
            }
            _ => unreachable!("only a read is stored"),
        }
    }

    /// Let `id` be the name of a dimension that is under `dims:`.
    pub fn bind_given(&mut self, at: Cursor, id: &Name, dimension: &Dimension) -> Result<()> {
        let Some(place) = self.given.iter().position(|given| given.id == *id) else {
            return at.error(format!("{id} is not under `dims:`"));
        };
        if !same_kind(&self.given[place].kind, dimension.kind()) {
            let known = signature(dimension.kind());
            return self.given[place]
                .at
                .error(format!("{id} is known to be {known}"));
        }
        // Its parents, each of which is bound before it.
        let mut left = dimension.header().in_order();
        let mut parents = Vec::new();
        for (at, parent) in &self.given[place].parents {
            let known = self.dimensions.get(parent).map(|known| &known.dimension);
            let role = left
                .iter()
                .position(|role| known == Some(&dimension.parents()[*role]));
            let Some(role) = role else {
                return at.error(format!("{id} is not known to be under {parent}"));
            };
            parents.push(left.remove(role).clone());
        }
        if let Some(role) = left.first() {
            let parent = dimension.parents()[*role].label();
            return self.given[place].at.error(format!(
                "{id} is known to be in {parent}, which has to be here"
            ));
        }
        self.bind_under(at, id, dimension.clone(), (place, 0), parents)
    }

    /// `row : key(rid)`
    pub fn given(&mut self) -> Result<()> {
        let at = self.text;
        let id = self.text.name()?;
        self.text.expect(":")?;
        let Some(kind) = self.kind()? else {
            return self
                .text
                .expected("`key`, `unkeyed`, `range` or `continuous`");
        };
        let parents = self.parents()?;
        if self.given.iter().any(|given| given.id == id) {
            return at.error(format!("the dimension {id} is there twice"));
        }
        if let DimensionKind::Continuous { domain } = &kind {
            let dimension = Dimension::continuous(self.label(&id), domain.clone());
            self.bind(at, &id, dimension, (self.given.len(), 0))?;
        }
        self.given.push(Given {
            id,
            kind,
            parents,
            at,
        });
        Ok(())
    }

    /// How a dimension's coordinates are told apart, if that is next.
    pub fn kind(&mut self) -> Result<Option<DimensionKind>> {
        let mut discrete = |word: &str, key| {
            let is_next = self.text.eat_word(word);
            is_next.then_some(DimensionKind::Discrete { key, ties: false })
        };
        if let Some(kind) = discrete("unkeyed", Key::None).or_else(|| discrete("range", Key::Range))
        {
            return Ok(Some(kind));
        }
        if self.text.eat_word("key") {
            let ties = self.text.eat("*");
            self.text.expect("(")?;
            let key = Key::Fields(self.names(")")?);
            return Ok(Some(DimensionKind::Discrete { key, ties }));
        }
        if self.text.eat_word("continuous") {
            self.text.expect("(")?;
            let contig = self.text.name()?;
            self.text.expect(",")?;
            self.text.expect("1..")?;
            let digits = self
                .text
                .rest()
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap_or_default();
            let Ok(length) = digits.parse() else {
                return self.text.expected("a length");
            };
            self.text.pass(digits.len());
            self.text.expect(")")?;
            let domain = Domain { contig, length };
            return Ok(Some(DimensionKind::Continuous { domain }));
        }
        Ok(None)
    }

    /// `in row` or `in (row, col)`, if that is next.
    fn parents(&mut self) -> Result<Vec<(Cursor<'a>, Name)>> {
        let mut parents = Vec::new();
        if self.text.eat_word("in") {
            let are_several = self.text.eat("(");
            loop {
                parents.push((self.text, self.text.name()?));
                if !are_several || !self.text.eat(",") {
                    break;
                }
            }
            if are_several {
                self.text.expect(")")?;
            }
        }
        Ok(parents)
    }

    /// `(R1.up, col)`, if that is next.
    fn spots(&mut self, start: &str, end: &str) -> Result<Option<Vec<Spot<'a>>>> {
        if !self.text.eat(start) {
            return Ok(None);
        }
        let mut spots = Vec::new();
        while !self.text.eat(end) {
            if !spots.is_empty() {
                self.text.expect(",")?;
            }
            let (at, name) = (self.text, self.text.name()?);
            let field = match self.text.eat(".") {
                true => Some((self.text.name()?, self.spots("[", "]")?)),
                false => None,
            };
            spots.push(Spot { at, name, field });
        }
        Ok(Some(spots))
    }

    /// Names with commas between them, up to `end`.
    pub fn names(&mut self, end: &str) -> Result<Vec<Name>> {
        let mut names = Vec::new();
        while !self.text.eat(end) {
            if !names.is_empty() {
                self.text.expect(",")?;
            }
            names.push(self.field_name()?);
        }
        Ok(names)
    }

    fn field_name(&mut self) -> Result<Name> {
        let name = self.text.name()?;
        match self.text.next_is(".") {
            true => self
                .text
                .error("reading some fields of a struct is not built yet"),
            false => Ok(name),
        }
    }

    pub fn known_frame(&mut self) -> Result<(Name, F)> {
        let at = self.text;
        let name = self.text.name()?;
        match self.frames.get(&name) {
            Some(built) => Ok((name, built.clone())),
            None => at.error(format!("no frame before this is called {name}")),
        }
    }

    pub fn is_known(&self, id: &Name) -> bool {
        self.dimensions.contains_key(id)
    }

    /// The label of a dimension that a text calls `id`: that name, or the one that it numbers.
    pub fn label<'b>(&self, id: &'b Name) -> &'b str {
        let label = without_number(id);
        let mut given = self.given.iter();
        let is_there = given.any(|given| *given.id == *label) || self.is_known(&label.into());
        match is_there || DIMENSION_WORDS.contains(&label) {
            true => label,
            false => id,
        }
    }

    pub fn dimension(&self, at: Cursor, id: &Name) -> Result<&Known> {
        match self.dimensions.get(id) {
            Some(known) => Ok(known),
            None => at.error(format!("no dimension is called {id}")),
        }
    }

    /// What the text calls a dimension, if it does.
    pub fn id_of(&self, dimension: &Dimension) -> Option<&Name> {
        let mut known = self.dimensions.iter();
        let (id, _) = known.find(|(_, known)| known.dimension == *dimension)?;
        Some(id)
    }

    /// Let `id` be the name of a dimension, which has one name.
    pub fn bind(
        &mut self,
        at: Cursor,
        id: &Name,
        dimension: Dimension,
        order: (usize, usize),
    ) -> Result<()> {
        self.bind_under(at, id, dimension, order, vec![])
    }

    fn bind_under(
        &mut self,
        at: Cursor,
        id: &Name,
        dimension: Dimension,
        order: (usize, usize),
        parents: Vec<Name>,
    ) -> Result<()> {
        if let Some(known) = self.dimensions.get(id) {
            return match known.dimension == dimension {
                true => Ok(()),
                false => at.error(format!("{id} is the name of another dimension")),
            };
        }
        let mut others = self.dimensions.iter();
        if let Some((other, _)) = others.find(|(_, known)| known.dimension == dimension) {
            return at.error(format!("this dimension is called {other}"));
        }
        let known = Known {
            dimension,
            order,
            parents,
        };
        self.dimensions.insert(id.clone(), known);
        Ok(())
    }

    /// `->? col (1:1, ord)`, or the same as `>=>? col`.
    pub fn arrow(&mut self) -> Result<Arrow<'a>> {
        let at = self.text;
        // The first `>` of `>->` is a fact, and the only one of `->` is not.
        let one_to_one = self.text.eat(">");
        let keeps_order = self.text.eat("=");
        if !keeps_order && !self.text.eat("-") {
            return at.expected("an arrow");
        }
        self.text.expect(">")?;
        let onto = self.text.eat(">");
        let never_na = !self.text.eat("?");
        const FACTS: [&str; 3] = ["1:1", "onto", "ord"];
        let into = self.text.name()?;
        let mut ahead = self.text;
        let is_fact = ahead.eat("(") && FACTS.iter().any(|fact| ahead.next_is_all(fact));
        let mut arrow = Arrow {
            at,
            is_call: false,
            into,
            under: match is_fact {
                true => None,
                false => self.spots("(", ")")?,
            },
            never_na,
            facts: [one_to_one, onto, keeps_order],
        };
        if self.text.eat("(") {
            loop {
                let Some(fact) = FACTS.iter().position(|fact| self.text.eat(fact)) else {
                    return self.text.expected("`1:1`, `onto` or `ord`");
                };
                arrow.facts[fact] = true;
                if self.text.eat(")") {
                    break;
                }
                self.text.expect(",")?;
            }
        }
        Ok(arrow)
    }

    /// The same, or `call -> allele`.
    fn field_arrow(&mut self) -> Result<Arrow<'a>> {
        let at = self.text;
        let is_call = self.text.eat_word(CALL);
        let arrow = self.arrow()?;
        if is_call && (!arrow.never_na || arrow.facts.contains(&true)) {
            return at.error("a call that holds coordinates is written `call -> allele`");
        }
        Ok(Arrow {
            at,
            is_call,
            ..arrow
        })
    }

    /// An index field is what the text says it is.
    pub fn check_arrow(&self, arrow: &Arrow, name: &Name, ty: &IndexType) -> Result<()> {
        let into = &self.dimension(arrow.at, &arrow.into)?.dimension;
        if *into != ty.into {
            return arrow
                .at
                .error(format!("{name} does not point into {}", arrow.into));
        }
        if arrow.under.is_some() && !into.is_ragged() {
            return arrow.at.error(format!("{} has no parents", arrow.into));
        }
        let known = facts(ty);
        let never_na = [("never NA", ty.never_na)];
        let said = [&[arrow.never_na][..], &arrow.facts].concat();
        for ((fact, holds), said) in never_na.into_iter().chain(known).zip(said) {
            if holds != said {
                let (is, not) = if holds {
                    ("is", "does not say so")
                } else {
                    ("is not", "says so")
                };
                return arrow
                    .at
                    .error(format!("{name} {is} known to be {fact}, and this {not}"));
            }
        }
        Ok(())
    }
}

impl<'a> Parser<'a, Built> {
    fn action(&mut self) -> Result<Action> {
        self.all_given()?;
        loop {
            if self.text.word() == "collect" {
                self.text.eat_word("collect");
                let (_, built) = self.known_frame()?;
                if !self.text.rest().is_empty() {
                    return self.text.expected("the end");
                }
                self.check_given()?;
                return Ok(Action::Collect(built.frame));
            }
            self.frame()?;
        }
    }

    /// Let the one dimension of `left` be one that was made from a dimension of `of`.
    fn bind_made(&mut self, left: &Left, frame: &Frame, of: &Frame) -> Result<()> {
        let slot = self.only_slot(left)?.clone();
        if self.dimensions.contains_key(&slot.id) {
            return slot.at.error(format!(
                "a new dimension is made here, and {} is an old one",
                slot.id
            ));
        }
        let [new, old] = [frame, of].map(Frame::only_role);
        let (Ok((_, new)), Ok((_, old))) = (new, old) else {
            unreachable!("a constructor takes a frame over one dimension");
        };
        let mut known = self.dimensions.values();
        let old = known
            .find(|known| known.dimension == *old)
            .expect("a frame before this has it");
        self.made += 1;
        let order = (old.order.0, self.made);
        self.bind(slot.at, &slot.id, new.clone(), order)
    }

    fn only_slot<'b>(&self, left: &'b Left<'a>) -> Result<&'b Slot<'a>> {
        match left.header.as_deref() {
            Some([only]) => Ok(only),
            _ => left
                .at
                .error(format!("{} is over one dimension", left.name)),
        }
    }

    fn left(&mut self) -> Result<Left<'a>> {
        let at = self.text;
        let name = self.text.name()?;
        if self.frames.contains_key(&name) {
            return at.error(format!("the frame {name} is there twice"));
        }
        let header = if self.text.eat("[") {
            Some(self.header()?)
        } else {
            None
        };
        let fields = if self.text.eat("{") {
            Some(self.fields()?)
        } else {
            None
        };
        Ok(Left {
            at,
            name,
            header,
            fields,
        })
    }

    fn header(&mut self) -> Result<Vec<Slot<'a>>> {
        let mut slots = Vec::new();
        while !self.text.eat("]") {
            if !slots.is_empty() {
                self.text.expect(",")?;
            }
            let at = self.text;
            let mut slot = Slot {
                at,
                role: None,
                id: self.text.name()?,
                under: self.spots("(", ")")?,
                kind: None,
                parents: vec![],
            };
            if self.text.eat(":") {
                slot.kind = self.kind()?;
                if slot.kind.is_none() && slot.under.is_none() {
                    slot.role = Some(slot.id);
                    slot.id = self.text.name()?;
                    slot.under = self.spots("(", ")")?;
                    if self.text.eat(":") {
                        slot.kind = self.kind()?;
                        if slot.kind.is_none() {
                            return self.text.expected("the key of a dimension");
                        }
                    }
                }
                slot.parents = self.parents()?;
            }
            slots.push(slot);
        }
        Ok(slots)
    }

    fn fields(&mut self) -> Result<Fields<'a>> {
        let are_added = self.text.eat("+");
        let mut fields = Vec::new();
        while !self.text.eat("}") {
            if !fields.is_empty() {
                self.text.expect(",")?;
            }
            let name = self.text.name()?;
            let arrow = if self.text.eat(":") {
                Some(self.field_arrow()?)
            } else {
                None
            };
            fields.push((name, arrow));
        }
        Ok(Fields { are_added, fields })
    }

    /// Add a frame that has what `left` says, whose dimensions are all known.
    fn add(&mut self, left: &Left<'a>, frame: Frame) -> Result<()> {
        let mut roles = Vec::new();
        for slot in left.header.iter().flatten() {
            let dimension = &self.dimension(slot.at, &slot.id)?.dimension;
            let role = slot.role.as_ref().unwrap_or(dimension.label());
            if frame.roles().get(role) != Some(dimension) || roles.contains(role) {
                return slot.at.error(format!(
                    "{} has no other role {role} over {}",
                    left.name, slot.id
                ));
            }
            if let Some(kind) = &slot.kind
                && !same_kind(kind, dimension.kind())
            {
                let known = signature(dimension.kind());
                return slot.at.error(format!("{} is known to be {known}", slot.id));
            }
            roles.push(role.clone());
        }
        if roles.len() != frame.roles().len() {
            return left.at.error(format!(
                "{} is over {} dimensions",
                left.name,
                frame.roles().len()
            ));
        }
        self.check_under(left, &frame)?;
        self.frames
            .insert(left.name.clone(), Built { frame, roles });
        Ok(())
    }

    /// Whether what is written of a frame says where the parents of its ragged dimensions are.
    fn check_under(&self, left: &Left<'a>, frame: &Frame) -> Result<()> {
        let header = frame.header();
        for slot in left.header.iter().flatten() {
            let known = self.dimension(slot.at, &slot.id)?;
            let role = slot.role.as_ref().unwrap_or(known.dimension.label());
            let nothing = Parents::new();
            let found = header.under.get(role).unwrap_or(&nothing);
            if slot.parents.is_empty() || slot.under.is_some() {
                self.is_under(slot.at, &slot.id, slot.under.as_deref(), header, found)?;
            }
            if slot.parents.is_empty() {
                continue;
            }
            let listed = slot.parents.iter().map(|(at, name)| {
                let role = self.role(*at, header, name)?;
                Ok(Place::Var(role.clone()))
            });
            let listed = listed.collect::<Result<Vec<_>>>()?;
            if !listed
                .iter()
                .eq(known.parents.iter().map(|name| &found[name]))
            {
                return slot.at.error(format!("{} is in other dimensions", slot.id));
            }
        }
        Ok(())
    }

    /// Whether the parents of what is over a dimension are where the text says, which are the only roles over
    /// their dimensions if it does not.
    fn is_under(
        &self,
        at: Cursor,
        id: &Name,
        written: Option<&[Spot<'a>]>,
        header: &Header,
        found: &Parents,
    ) -> Result<()> {
        let known = self.dimension(at, id)?;
        let Some(written) = written else {
            for (name, place) in found {
                let over = &known.dimension.parents()[name];
                if !is_only(header, place, over) {
                    let over = over.label();
                    return at.error(format!("this does not say which {over} {id} is in"));
                }
            }
            return Ok(());
        };
        if written.len() != known.parents.len() {
            let parents = known.parents.len();
            return at.error(format!(
                "{id} is in {parents} dimensions, and this has {}",
                written.len()
            ));
        }
        for (spot, name) in written.iter().zip(&known.parents) {
            if self.spot(spot, header)?.source() != found[name] {
                let over = known.dimension.parents()[name].label();
                return spot.at.error(format!("{id} is in another {over}"));
            }
        }
        Ok(())
    }

    /// The role that a header has under this name: that of its dimension, or its own.
    fn role<'b>(&self, at: Cursor, header: &'b Header, name: &Name) -> Result<&'b Name> {
        let mut roles = header.roles.iter();
        let found = roles.find(|(role, over)| match *role == over.label() {
            true => self.id_of(over) == Some(name),
            false => *role == name,
        });
        match found {
            Some((role, _)) => Ok(role),
            None => at.error(format!("no dimension here is called {name}")),
        }
    }

    fn spot(&self, spot: &Spot<'a>, header: &Header) -> Result<Place> {
        let Some((field, at)) = &spot.field else {
            let role = self.role(spot.at, header, &spot.name)?;
            return Ok(Place::Var(role.clone()));
        };
        let Some(Built { frame, roles }) = self.frames.get(&spot.name) else {
            return spot
                .at
                .error(format!("no frame before this is called {}", spot.name));
        };
        if !matches!(frame.field(field), Some(FieldType::Index(_))) {
            return spot.at.error(format!("{field} is not an index field"));
        }
        let places = match at {
            Some(at) => at
                .iter()
                .map(|spot| self.spot(spot, header))
                .collect::<Result<Vec<_>>>()?,
            None => {
                let only = roles.iter().map(|role| {
                    let over = &frame.roles()[role];
                    match only_over(&header.roles, over) {
                        Some(role) => Ok(Place::Var(role.clone())),
                        None => spot.at.error(format!(
                            "{}.{field} needs its subscripts, since no one dimension here is its {}",
                            spot.name,
                            over.label()
                        )),
                    }
                });
                only.collect::<Result<Vec<_>>>()?
            }
        };
        if places.len() != roles.len() {
            let count = roles.len();
            return spot.at.error(format!(
                "this needs a subscript for each of {count} dimensions"
            ));
        }
        let cell = Cell {
            frame: frame.clone(),
            at: roles.iter().cloned().zip(places).collect(),
        };
        Ok(Place::Through(cell.into(), field.clone()))
    }

    /// Whether a field is what its arrow says, and where, or needs none.
    fn has_arrow(
        &self,
        at: Cursor<'a>,
        arrow: Option<&Arrow<'a>>,
        name: &Name,
        frame: &Frame,
    ) -> Result<()> {
        let is_index = matches!(frame.field(name), Some(FieldType::Index(_)));
        match arrow {
            Some(arrow) => self.is_arrow(arrow, name, frame),
            None if is_index => at.error(format!("{name} is an index field, so it has an arrow")),
            None if frame.held(name).is_some() => at.error(format!(
                "{name} holds coordinates, so it is written `{name}: call -> …`"
            )),
            None => Ok(()),
        }
    }

    fn is_arrow(&self, arrow: &Arrow<'a>, name: &Name, frame: &Frame) -> Result<()> {
        if arrow.is_call {
            let Some(held) = frame.held(name) else {
                return arrow
                    .at
                    .error(format!("{name} is not a call that holds coordinates"));
            };
            if self.dimension(arrow.at, &arrow.into)?.dimension != held.into {
                let into = &arrow.into;
                return arrow
                    .at
                    .error(format!("the numbers in {name} do not count {into}"));
            }
            if arrow.under.is_some() && !held.into.is_ragged() {
                return arrow.at.error(format!("{} has no parents", arrow.into));
            }
            let written = arrow.under.as_deref();
            return self.is_under(arrow.at, &arrow.into, written, frame.header(), &held.under);
        }
        let Some(FieldType::Index(ty)) = frame.field(name) else {
            return arrow.at.error(format!("{name} is not an index field"));
        };
        self.check_arrow(arrow, name, ty)?;
        let (written, found) = (arrow.under.as_deref(), frame.lands_under(name));
        self.is_under(arrow.at, &arrow.into, written, frame.header(), &found)
    }

    /// The name of the index field that a constructor adds.
    fn added(&self, left: &Left<'a>) -> Result<Name> {
        match &left.fields {
            Some(Fields {
                are_added: true,
                fields,
            }) if fields.len() == 1 => Ok(fields[0].0.clone()),
            _ => left.at.error(format!(
                "{} has the fields of another and one more, as in {{+ up: -> col}}",
                left.name
            )),
        }
    }

    /// Add a frame that a constructor made, with the index field it adds.
    fn add_with_index(&mut self, left: &Left<'a>, frame: Frame) -> Result<()> {
        let Some(Fields { fields, .. }) = &left.fields else {
            unreachable!("the index field was read before");
        };
        let (name, arrow) = &fields[0];
        self.has_arrow(left.at, arrow.as_ref(), name, &frame)?;
        self.add(left, frame)
    }

    /// Whether the dimension that a constructor gives a key has it in the text.
    fn has_key(&self, left: &Left<'a>) -> Result<()> {
        let slot = self.only_slot(left)?;
        match slot.kind {
            Some(_) => Ok(()),
            None => slot
                .at
                .error(format!("{} has a new key, which has to be here", slot.id)),
        }
    }

    fn frame(&mut self) -> Result<()> {
        let left = self.left()?;
        let mut second = None;
        if self.text.eat(",") {
            second = Some(self.left()?);
        }
        self.text.expect("=")?;
        let word = self.text.word();
        let of = |error: FrameError| match left.at.error::<()>(format!("{}: {error}", left.name)) {
            Err(error) => error,
            Ok(()) => unreachable!("it is an error"),
        };
        let mut after = self.text;
        after.eat_word(word);
        let is_called = after.next_is("(");
        if second.is_some() && !(word == "group" && is_called) {
            return self.text.expected("`group(`, which alone makes two frames");
        }
        match word {
            "read" => {
                self.text.eat_word(word);
                return self.read(&left);
            }
            "points" | "filter" | "sort" | "group" | "elements" | "lookup" if is_called => {
                self.text.eat_word(word);
                self.text.expect("(")?;
            }
            "join" | "unnest" | "concat" | "range" | "blocks" | "block_of" if is_called => {
                return self.text.error(format!("{word} is not built yet"));
            }
            _ => return self.statement(&left),
        }
        if word == "points" {
            let at = self.text;
            let id = self.text.name()?;
            self.text.expect(")")?;
            let dimension = self.dimension(at, &id)?.dimension.clone();
            if dimension.domain().is_none() {
                return at.error(format!("{id} is not continuous"));
            }
            let points = Frame::points(&dimension).map_err(of)?;
            self.are_fields(&left, &points)?;
            return self.add(&left, points);
        }
        let given = self.known_frame()?.1.frame;
        match word {
            "elements" => {
                self.text.expect(".")?;
                let field = self.text.name()?;
                self.text.expect(")")?;
                self.elements(&left, &given, &field)
            }
            "filter" => {
                self.text.expect(",")?;
                let mut field = |_: &mut Cursor<'a>, name: Name| Ok(Expr::field(THIS, &name));
                let keep = parse_expr(&mut self.text, &mut field)?;
                self.text.expect(")")?;
                let frame = given.filter(&keep, &self.added(&left)?).map_err(of)?;
                self.bind_made(&left, &frame, &given)?;
                self.add_with_index(&left, frame)
            }
            "sort" => {
                let by = self.by()?;
                self.has_key(&left)?;
                let index = self.added(&left)?;
                let mut frame = given.sort(&by, &index).map_err(of)?;
                // The key can have other names than the fields that its values come from.
                if let Some(kind) = &self.only_slot(&left)?.kind
                    && let DimensionKind::Discrete {
                        key: Key::Fields(key),
                        ties: true,
                    } = kind
                    && key.len() == by.len()
                {
                    let label = given.only_role().map_err(of)?.1.label().clone();
                    let new = Dimension::new(label, kind.clone());
                    frame = given.sort_onto(&by, &index, new).map_err(of)?;
                }
                self.bind_made(&left, &frame, &given)?;
                self.add_with_index(&left, frame)
            }
            "group" => {
                let by = self.by()?;
                let (groups, members) = match &second {
                    Some(second) => {
                        let (groups, members) =
                            given.group(&by, &self.added(second)?).map_err(of)?;
                        (groups, Some((second, members)))
                    }
                    None => (given.groups(&by).map_err(of)?, None),
                };
                self.bind_made(&left, &groups, &given)?;
                self.has_key(&left)?;
                self.are_fields(&left, &groups)?;
                self.add(&left, groups)?;
                members.map_or(Ok(()), |(left, members)| self.add_with_index(left, members))
            }
            _ => {
                self.text.expect(".")?;
                self.text.expect("{")?;
                let at = self.names("}")?;
                if !self.text.eat_word("in") {
                    return self.text.expected("`in`");
                }
                let into = self.known_frame()?.1.frame;
                let mut matches = Match::Equal;
                if self.text.eat(",") {
                    matches = if self.text.eat_word("group") {
                        Match::Group
                    } else if self.text.eat_word("contains") {
                        Match::Contains
                    } else if self.text.eat_word("number") {
                        Match::Number
                    } else {
                        return self.text.error(
                            "a lookup is by equal keys, in a `group`, in what `contains` the value, or by \
                             `number`",
                        );
                    };
                }
                self.text.expect(")")?;
                let index = self.added(&left)?;
                let frame = match matches {
                    Match::Equal => given.lookup(&at, &into, &index),
                    Match::Group if !is_group_of(&into, &given, &at) => {
                        return left
                            .at
                            .error("this is not a lookup in the groups of the same dimension");
                    }
                    Match::Group => given.lookup_matching(&at, &into, &index, Match::Group),
                    Match::Contains => match &at[..] {
                        [at] => given.lookup_containing(at, &into, &index),
                        _ => return left.at.error("an interval contains one value"),
                    },
                    Match::Number => match &at[..] {
                        [at] => given.lookup_number(at, &into, &index),
                        _ => return left.at.error("one call is looked up by its numbers"),
                    },
                };
                self.add_with_index(&left, frame.map_err(of)?)
            }
        }
    }

    /// Add the elements of an array. The dimension that is new in the header is theirs, and has the rest of the
    /// roles after `in`.
    fn elements(&mut self, left: &Left<'a>, of: &Frame, field: &Name) -> Result<()> {
        let slots = left.header.iter().flatten();
        let mut new = slots.filter(|slot| !self.dimensions.contains_key(&slot.id));
        let (Some(slot), None) = (new.next(), new.next()) else {
            return left
                .at
                .error("this makes one new dimension, as in `elem : range in row`");
        };
        let is_range = DimensionKind::Discrete {
            key: Key::Range,
            ties: false,
        };
        if slot.role.is_some() || slot.under.is_some() || slot.kind != Some(is_range) {
            let id = &slot.id;
            return slot.at.error(format!(
                "a new dimension is written with its key and parents, as in `{id} : range in row`"
            ));
        }
        let frame = match of.elements(field, self.label(&slot.id)) {
            Ok(frame) => frame,
            Err(error) => return left.at.error(format!("{}: {error}", left.name)),
        };
        let parents = slot.parents.iter();
        let parents = parents.map(|(at, name)| self.role(*at, of.header(), name).cloned());
        let parents = parents.collect::<Result<Vec<_>>>()?;
        if parents.len() != of.roles().len() {
            let count = of.roles().len();
            return slot
                .at
                .error(format!("{} is in each of {count} dimensions", slot.id));
        }
        self.made += 1;
        let known = of.roles().values().filter_map(|over| {
            let mut known = self.dimensions.values();
            known.find(|known| known.dimension == *over)
        });
        let order = (
            known.map(|known| known.order.0).max().unwrap_or(0),
            self.made,
        );
        let new = &frame.roles()[self.label(&slot.id)];
        self.bind_under(slot.at, &slot.id, new.clone(), order, parents)?;
        self.are_fields(left, &frame)?;
        self.add(left, frame)
    }

    /// The fields that a sort or a group is by, up to the end of the call.
    fn by(&mut self) -> Result<Vec<Name>> {
        if self.text.eat(")") {
            return Ok(vec![]);
        }
        self.text.expect(",")?;
        let by = self.names(")");
        if by.is_err() && self.text.word() == "desc" {
            return self
                .text
                .error("sorting in descending order is not built yet");
        }
        by
    }

    /// Whether the text has the names of the frame's fields.
    fn are_fields(&self, left: &Left<'a>, frame: &Frame) -> Result<()> {
        let found = left.fields.iter().filter(|fields| !fields.are_added);
        let found: Vec<_> = found.flat_map(|fields| &fields.fields).collect();
        let names = found.iter().map(|(name, _)| name);
        if !names.eq(frame.fields().map(|(name, _)| name)) {
            return left
                .at
                .error(format!("{} has other fields: {frame}", left.name));
        }
        for (name, arrow) in found {
            self.has_arrow(left.at, arrow.as_ref(), name, frame)?;
        }
        Ok(())
    }

    /// `mt@1.R {rid, AF}`
    fn read(&mut self, left: &Left<'a>) -> Result<()> {
        let at = self.text;
        let stored = self.stored_frame()?;
        let name = match stored.kind() {
            FrameKind::Read { name, .. } => name.clone(),
            _ => unreachable!("only a read is stored"),
        };
        self.text.expect("{")?;
        let mut names = Vec::new();
        let mut arrows = Vec::new();
        let mut calls = Vec::new();
        while !self.text.eat("}") {
            if !names.is_empty() {
                self.text.expect(",")?;
            }
            let field = self.field_name()?;
            let mut arrow = None;
            if self.text.eat(":") {
                arrow = Some(self.field_arrow()?);
                if !self.text.eat_word("in") {
                    return self
                        .text
                        .expected("`in` and the frame that lists what the calls count");
                }
                calls.push((field.clone(), self.known_frame()?.1.frame));
            }
            names.push(field);
            arrows.push(arrow);
        }
        if self.text.word() == "where" {
            return self.text.error("a read of some intervals is not built yet");
        }
        let mut fields = Vec::new();
        for field in &names {
            match stored.field(field) {
                Some(FieldType::Value(ty)) => fields.push((field.clone(), ty.clone())),
                _ => return at.error(format!("{name} has no field {field}")),
            }
        }

        let slots = left.header.iter().flatten().map(|slot| {
            let (_, over) = self.stored_role(slot.at, &stored, slot.role.as_ref(), &slot.id)?;
            Ok((slot, over))
        });
        let slots = slots.collect::<Result<Vec<_>>>()?;
        let is_under = |(_, over): &(_, Dimension), (_, other): &(_, Dimension)| {
            let mut parents = over.parents().values();
            parents.any(|over| over == other)
        };
        for (slot, over) in after_needed(slots, is_under) {
            self.bind_given(slot.at, &slot.id, &over)?;
        }
        let FrameKind::Read { source, name, .. } = stored.kind() else {
            unreachable!("only a read was found");
        };
        let frame = match Frame::read_calls(source, name, stored.roles().clone(), fields, calls) {
            Ok(frame) => frame,
            Err(error) => return at.error(error.to_string()),
        };
        self.add(left, frame.clone())?;
        for (field, arrow) in names.iter().zip(&arrows) {
            // The dataset says what they hold.
            self.has_arrow(at, arrow.as_ref(), field, &stored)?;
            self.has_arrow(at, arrow.as_ref(), field, &frame)?;
        }
        Ok(())
    }

    /// `{ … }`, `F1.{a, b}[r, c]`, or both with a `+` between them.
    fn statement(&mut self, left: &Left<'a>) -> Result<()> {
        if left.fields.is_some() {
            return left
                .at
                .error(format!("{} says which fields it has after `=`", left.name));
        }
        let mut header: Option<Vec<(Name, Dimension)>> = match &left.header {
            None => None,
            Some(slots) => {
                let mut header: Vec<(Name, Dimension)> = Vec::new();
                for slot in slots {
                    let dimension = self.dimension(slot.at, &slot.id)?.dimension.clone();
                    let role = slot.role.as_ref().unwrap_or(dimension.label()).clone();
                    if header.iter().any(|(other, _)| *other == role) {
                        return slot.at.error(format!(
                            "{} already has a role {role}, so {} needs another one",
                            left.name, slot.id
                        ));
                    }
                    header.push((role, dimension));
                }
                Some(header)
            }
        };
        let mut outputs: Vec<(Name, Option<Name>)> = Vec::new();
        let mut arrows: Vec<(Cursor, Name, Option<Arrow>)> = Vec::new();
        let mut branches = vec![Draft::default()];
        let mut has_lines = true;
        if !self.text.next_is("{") {
            let (name, base) = self.known_frame()?;
            let fields = match self.text.eat(".") {
                true => {
                    self.text.expect("{")?;
                    self.names("}")?
                }
                false => base.frame.fields().map(|(name, _)| name.clone()).collect(),
            };
            let draft = &mut branches[0];
            let is_elsewhere = self.text.next_is("[");
            if !is_elsewhere {
                let own = base
                    .roles
                    .iter()
                    .map(|role| (role.clone(), base.frame.roles()[role].clone()));
                header.get_or_insert_with(|| own.collect());
            }
            let Some(header) = &header else {
                return left
                    .at
                    .error(format!("{} needs its dimensions here", left.name));
            };
            let input = if is_elsewhere {
                let input = self.input(draft, &name)?;
                let mut to = BTreeMap::new();
                for (role, over) in header {
                    let mut vars = draft.vars.iter().filter(|(_, other)| other == over);
                    let (Some((var, _)), None) = (vars.next(), vars.next()) else {
                        return left
                            .at
                            .error(format!("{name} is not read at one variable for {role}"));
                    };
                    to.insert(role.clone(), Subscript::Var(var.clone()));
                }
                draft.to = Some(to);
                input
            } else {
                // The lines say what the variables are called, and without any it does not matter.
                let mut names: Vec<Name> =
                    (0..header.len()).map(|i| format!("x{i}").into()).collect();
                let mut ahead = self.text;
                if ahead.eat("+") && ahead.eat("{") {
                    ahead.name()?;
                    ahead.expect("[")?;
                    for (i, name) in names.iter_mut().enumerate() {
                        if i > 0 {
                            ahead.expect(",")?;
                        }
                        *name = ahead.name()?;
                        if ahead.eat(":") {
                            *name = ahead.name()?;
                        }
                    }
                }
                let at = header.iter().zip(&names);
                let at: BTreeMap<_, _> = at
                    .map(|((role, _), var)| (role.clone(), Subscript::Var(var.clone())))
                    .collect();
                draft.vars = names
                    .into_iter()
                    .zip(header.iter().map(|(_, over)| over.clone()))
                    .collect();
                draft.inputs.push(Input {
                    name: name.clone(),
                    frame: base.frame.clone(),
                    at: at.clone(),
                });
                draft.to = Some(at);
                name.clone()
            };
            for field in fields {
                let read = FieldRef {
                    input: input.clone(),
                    field: field.clone(),
                };
                draft.values.push(match base.frame.field(&field) {
                    Some(FieldType::Index(_)) => Body::Index(Subscript::Through(read)),
                    _ => Body::Term(Term::value(Expr::Field(read))),
                });
                draft.names.push(field.clone());
                outputs.push((field, None));
            }
            has_lines = self.text.eat("+");
        }
        let Some(header) = header else {
            return left
                .at
                .error(format!("{} needs its dimensions here", left.name));
        };
        if has_lines {
            self.text.expect("{")?;
            while !self.text.eat("}") {
                self.line(&header, &mut branches, &mut outputs, &mut arrows)?;
            }
        }

        let mut orders = Vec::new();
        let mut finished = Vec::new();
        for draft in branches {
            if draft.to.is_none() {
                return left.at.error(format!("{} has no line", left.name));
            }
            if draft.values.len() != outputs.len() {
                return left.at.error(format!(
                    "each branch of {} has a line for every field",
                    left.name
                ));
            }
            let (branch, order) = self.finish(draft, &header)?;
            finished.push(branch);
            orders.push(order);
        }
        let frame = match Frame::index(Statement {
            branches: finished,
            outputs,
        }) {
            Ok(frame) => frame,
            Err(error) => return left.at.error(format!("{}: {error}", left.name)),
        };
        let FrameKind::Index(statement) = frame.kind() else {
            unreachable!("a statement was built");
        };
        for (branch, has_order) in statement.branches.iter().zip(orders) {
            for ((name, aggregator), value) in statement.outputs.iter().zip(&branch.values) {
                if let Body::Term(term) = value
                    && !has_order
                    && needs_order(branch, aggregator.as_ref(), term)
                {
                    return left.at.error(format!(
                        "what {name} gets depends on the order of its variables, so they have to be after `over`"
                    ));
                }
            }
        }
        for (at, name, arrow) in &arrows {
            self.has_arrow(*at, arrow.as_ref(), name, &frame)?;
        }
        self.check_under(left, &frame)?;
        let roles = header.into_iter().map(|(role, _)| role).collect::<Vec<_>>();
        if roles.len() != frame.roles().len() {
            return left
                .at
                .error(format!("two dimensions of {} have one role", left.name));
        }
        self.frames
            .insert(left.name.clone(), Built { frame, roles });
        Ok(())
    }

    /// `x[r] <- mean(E.DP[r, c])  over …  for …  where …`
    fn line(
        &mut self,
        header: &[(Name, Dimension)],
        branches: &mut Vec<Draft<'a>>,
        outputs: &mut Vec<(Name, Option<Name>)>,
        arrows: &mut Vec<(Cursor<'a>, Name, Option<Arrow<'a>>)>,
    ) -> Result<()> {
        let at = self.text;
        if self.text.next_is("[") {
            // Only a place that is written to, in a frame without fields.
            if !outputs.is_empty() {
                return self.text.expected("the name of a field");
            }
            if branches.last().is_some_and(|draft| draft.to.is_some()) {
                branches.push(Draft::default());
            }
            let draft = branches.last_mut().expect("there is one");
            draft.to = Some(self.subscripts(draft, header)?);
            let nothing = Body::Term(Term::of(vec![]));
            return self.clauses(draft, nothing).map(|_| ());
        }
        let name = self.text.name()?;
        if branches
            .last()
            .is_some_and(|draft| draft.names.contains(&name))
        {
            branches.push(Draft::default());
        }
        let is_first = branches.len() == 1;
        let draft = branches.last_mut().expect("there is one");
        let place = draft.names.len();
        if !is_first && outputs.get(place).is_none_or(|(first, _)| *first != name) {
            return at.error("every branch has the same fields in one order");
        }
        let to = self.subscripts(draft, header)?;
        match &draft.to {
            None => draft.to = Some(to),
            Some(first) if *first != to => {
                return at.error("the lines of a branch write to one place, and this is another");
            }
            Some(_) => {}
        }
        let mut arrow = None;
        if self.text.eat(":") {
            arrow = Some(self.field_arrow()?);
        }
        let mut aggregator = None;
        let value = if self.text.eat("<-") {
            let function = self.text.name()?;
            self.text.expect("(")?;
            let mut args = Vec::new();
            while !self.text.eat(")") {
                if !args.is_empty() {
                    self.text.expect(",")?;
                }
                args.push(self.expr(draft)?);
            }
            aggregator = Some(function);
            Body::Term(Term::of(args))
        } else {
            self.text.expect("=")?;
            if self.text.word() == "scan" {
                return self.text.error("a scan is not built yet");
            }
            match arrow.as_ref().is_some_and(|arrow| !arrow.is_call) {
                true => Body::Index(self.subscript(draft, None)?),
                false => Body::Term(Term::value(self.expr(draft)?)),
            }
        };
        arrows.push((at, name.clone(), arrow));
        let value = self.clauses(draft, value)?;
        if is_first {
            outputs.push((name.clone(), aggregator));
        } else if outputs[place].1 != aggregator {
            return at.error(format!("{name} has another aggregator in the first branch"));
        }
        draft.names.push(name);
        draft.values.push(value);
        Ok(())
    }

    fn clauses(&mut self, draft: &mut Draft<'a>, mut value: Body<Expr>) -> Result<Body<Expr>> {
        loop {
            let at = self.text;
            let word = self.text.word();
            match word {
                "over" | "for" => {
                    self.text.eat_word(word);
                    let mut names = vec![self.text.name()?];
                    while self.text.eat(",") {
                        names.push(self.text.name()?);
                    }
                    let mut has_more = self.text.eat_word("in");
                    while has_more {
                        let (frame, built) = self.known_frame()?;
                        if self.text.next_is("[") {
                            self.input(draft, &frame)?;
                        } else {
                            let ([var], Ok((role, over))) = (&names[..], built.frame.only_role())
                            else {
                                return at.error(format!("{frame} needs its subscripts here"));
                            };
                            add_var(draft, var, over);
                            let to = [(role.clone(), Subscript::Var(var.clone()))].into();
                            let place = draft.inputs.len();
                            add_input(draft, place, &frame, &built.frame, to);
                        }
                        has_more = self.text.eat(",");
                    }
                    let is_there = |name: &Name| draft.vars.iter().any(|(var, _)| var == name);
                    if let Some(name) = names.iter().find(|name| !is_there(name)) {
                        return at.error(format!(
                            "no frame here is read at {name}, so it needs an `in`"
                        ));
                    }
                    if word == "over" {
                        draft.over.push((at, names));
                    }
                }
                "weight" if measure(&mut self.text.clone())?.is_some() => {
                    let found = measure(&mut self.text)?;
                    match &mut value {
                        Body::Term(term) if term.measure.is_none() => term.measure = found,
                        Body::Term(_) => return at.error("a line has one measure"),
                        Body::Index(_) => return at.error("a coordinate has no weight"),
                    }
                }
                "where" | "weight" => {
                    self.text.eat_word(word);
                    let weight = self.expr(draft)?;
                    match &mut value {
                        Body::Term(term) if term.weight.is_none() => term.weight = Some(weight),
                        Body::Term(_) => {
                            return at
                                .error("a condition and a weight in one line are not built yet");
                        }
                        Body::Index(_) => return at.error("a coordinate has no weight"),
                    }
                }
                _ => return Ok(value),
            }
        }
    }

    fn expr(&mut self, draft: &mut Draft<'a>) -> Result<Expr> {
        let mut text = self.text;
        let read = parse_expr(&mut text, &mut |text, frame| {
            self.text = *text;
            let field = self.field(draft, text, &frame);
            *text = self.text;
            field.map(Expr::Field)
        })?;
        self.text = text;
        Ok(read)
    }

    /// The rest of `E.DP[r, c]`, after the name of the frame.
    fn field(&mut self, draft: &mut Draft<'a>, at: &Cursor<'a>, frame: &Name) -> Result<FieldRef> {
        if !self.frames.contains_key(frame) {
            return at.error(format!("no frame before this is called {frame}"));
        }
        self.text.expect(".")?;
        let field = self.text.name()?;
        Ok(FieldRef {
            input: self.input(draft, frame)?,
            field,
        })
    }

    /// Read the subscripts of a frame, and add an input that is read there. Returns what the branch calls
    /// it.
    fn input(&mut self, draft: &mut Draft<'a>, name: &Name) -> Result<Name> {
        let Built { frame, roles } = self.frames[name].clone();
        // Before those that its subscripts go through.
        let place = draft.inputs.len();
        let header: Vec<_> = roles
            .into_iter()
            .map(|role| (role.clone(), frame.roles()[&role].clone()))
            .collect();
        let at = self.subscripts(draft, &header)?;
        Ok(add_input(draft, place, name, &frame, at))
    }

    /// `[r, C1.up[c]]`, or `[row: r, row2: r2]` for a frame that has a dimension twice.
    fn subscripts(
        &mut self,
        draft: &mut Draft<'a>,
        header: &[(Name, Dimension)],
    ) -> Result<BTreeMap<Name, Subscript>> {
        let start = self.text;
        self.text.expect("[")?;
        let mut over: Vec<&Dimension> = Vec::new();
        for (_, dimension) in header {
            if !over.contains(&dimension) {
                over.push(dimension);
            }
        }
        let is_repeated = over.len() < header.len();
        let mut at = BTreeMap::new();
        for i in 0.. {
            if self.text.eat("]") {
                break;
            }
            if i > 0 {
                self.text.expect(",")?;
            }
            let slot = self.text;
            let found = match self.text.is_name_before(":") {
                true => {
                    let role = self.text.name()?;
                    self.text.expect(":")?;
                    header.iter().find(|(other, _)| *other == role)
                }
                false if is_repeated => {
                    return slot.error(
                        "the frame has a dimension twice, so this needs its role, as in `row: c`",
                    );
                }
                false => header.get(i),
            };
            let Some((role, over)) = found else {
                return slot.error("the frame has no such dimension");
            };
            let subscript = self.subscript(draft, Some(over))?;
            at.insert(role.clone(), subscript);
        }
        match at.len() == header.len() {
            true => Ok(at),
            false => start.error(format!(
                "this needs a subscript for each of {} dimensions",
                header.len()
            )),
        }
    }

    /// A variable, over a dimension that this may be the first to say, or an index field.
    fn subscript(&mut self, draft: &mut Draft<'a>, over: Option<&Dimension>) -> Result<Subscript> {
        let at = self.text;
        let name = self.text.name()?;
        if self.text.next_is(".") {
            return self.field(draft, &at, &name).map(Subscript::Through);
        }
        if let Some(over) = over {
            add_var(draft, &name, over);
        }
        Ok(Subscript::Var(name))
    }

    /// A branch, and whether it says in which order its reduced variables are.
    fn finish(
        &self,
        draft: Draft<'a>,
        header: &[(Name, Dimension)],
    ) -> Result<(Branch<Expr>, bool)> {
        let Draft {
            vars,
            inputs,
            to,
            over,
            values,
            ..
        } = draft;
        let mut branch = Branch {
            vars: vec![],
            inputs,
            clauses: vec![],
            values,
            to: to.unwrap_or_default(),
        };
        // Those that say where to write, in order.
        let mut kept: Vec<&Name> = Vec::new();
        fn keep<'b>(inputs: &'b [Input], at: &'b Subscript, kept: &mut Vec<&'b Name>) {
            match at {
                Subscript::Var(var) if !kept.contains(&var) => kept.push(var),
                Subscript::Var(_) => {}
                Subscript::Through(field) => {
                    let through = inputs.iter().filter(|input| input.name == field.input);
                    through
                        .flat_map(|input| input.at.values())
                        .for_each(|at| keep(inputs, at, kept));
                }
            }
        }
        for (role, _) in header {
            branch
                .to
                .get(role)
                .into_iter()
                .for_each(|at| keep(&branch.inputs, at, &mut kept));
        }
        let mut reduced: Vec<&Name> = vars
            .iter()
            .map(|(var, _)| var)
            .filter(|var| !kept.contains(var))
            .collect();
        let order = |var: &Name| {
            let (_, over) = vars.iter().find(|(other, _)| other == var)?;
            let mut known = self.dimensions.values();
            known
                .find(|known| known.dimension == *over)
                .map(|known| known.order)
        };
        let is_under = |var: &&Name, other: &&Name| {
            let parents = branch.parents(&Subscript::Var((*var).clone()));
            let mut parents = parents.values();
            parents.any(|parent| parent.vars().contains(other))
        };
        kept.sort_by_key(|var| order(var));
        reduced.sort_by_key(|var| order(var));
        let kept = after_needed(kept, is_under);
        let reduced = after_needed(reduced, is_under);
        let mut ordered: Option<&Vec<Name>> = None;
        for (at, names) in &over {
            if let Some(name) = names.iter().find(|name| kept.contains(name)) {
                return at.error(format!("{name} is kept, so it is not after `over`"));
            }
            if reduced.len() < 2 || names.len() < reduced.len() {
                continue;
            }
            if ordered.is_some_and(|first| first != names) {
                return at.error("another line of this branch has its variables in another order");
            }
            ordered = Some(names);
        }
        let reduced: Vec<Name> = match ordered {
            Some(names) => names.clone(),
            None => reduced.into_iter().cloned().collect(),
        };
        let in_order = kept.into_iter().chain(&reduced);
        let vars = in_order
            .filter_map(|var| vars.iter().find(|(other, _)| other == var))
            .cloned();
        branch.vars = vars.collect();
        let clauses = reduced.iter().map(|var| (var.clone(), Clause::Reduce));
        branch.clauses = clauses.collect();
        Ok((branch, ordered.is_some()))
    }
}

fn add_var(draft: &mut Draft, name: &Name, over: &Dimension) {
    if !draft.vars.iter().any(|(var, _)| var == name) {
        draft.vars.push((name.clone(), over.clone()));
    }
}

/// Add an input at a place among them, unless there is one that reads the same.
fn add_input(
    draft: &mut Draft,
    place: usize,
    name: &Name,
    frame: &Frame,
    at: BTreeMap<Name, Subscript>,
) -> Name {
    let mut inputs = draft.inputs.iter();
    if let Some(same) = inputs.find(|input| input.frame == *frame && input.at == at) {
        return same.name.clone();
    }
    let taken: Vec<&Name> = draft.inputs.iter().map(|input| &input.name).collect();
    let name = unused_name(&taken, name);
    draft.inputs.insert(
        place,
        Input {
            name: name.clone(),
            frame: frame.clone(),
            at,
        },
    );
    name
}

/// Whether every coordinate of `of` is in one of these groups: they are those of the same dimension, by
/// fields that have the same values.
fn is_group_of(groups: &Frame, of: &Frame, at: &[Name]) -> bool {
    let FrameKind::Group { of: grouped, by } = groups.kind() else {
        return false;
    };
    let dimension = |frame: &Frame| frame.only_role().map(|(_, dimension)| dimension.clone());
    let source =
        |frame: &Frame, field: &Name| Cell::alone(frame, Place::Var(THIS.into())).source(field);
    let mut both = by.iter().zip(at);
    dimension(grouped) == dimension(of)
        && by.len() == at.len()
        && at.iter().all(|name| of.field(name).is_some())
        && both.all(|(by, at)| source(grouped, by) == source(of, at))
}
