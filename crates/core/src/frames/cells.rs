//! What a statement reads, without the names it gives its inputs, and rebuilding a statement that
//! reads something else. The passes work on these.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;

use super::{
    Body, Dimension, Frame, FrameError, FrameKind, Input, Line, Loop, Output, Statement, Subscript,
    THIS, Term,
};
use crate::expr::{Expr, FieldRef, TypedKind};
use crate::types::{HailType, Name, Value};

/// Why the passes have nothing to do for blocks.
pub(crate) const NO_BLOCKS: &str = "only the meaning of a scheduled frame has blocks";

/// Why they have nothing to do for ragged dimensions yet.
pub(crate) const NO_RAGGED: &str = "a program with a ragged dimension is rejected";

/// One place in a frame, or all of its fields there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cell {
    pub frame: Frame,
    pub at: BTreeMap<Name, Place>,
}

/// A coordinate: a [`Subscript`] with the frame it goes through written out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Var(Name),
    Through(Box<Cell>, Name),
}

impl Cell {
    pub fn of(over: &Loop, input: &Name) -> Cell {
        let input = over.input(input).expect("the type checker found it");
        let at = input.at.iter();
        Cell {
            frame: input.frame.clone(),
            at: at
                .map(|(role, at)| (role.clone(), Place::of(over, at)))
                .collect(),
        }
    }

    /// The cell a frame over one dimension has at a place.
    pub fn alone(frame: &Frame, at: Place) -> Cell {
        let (role, _) = frame.only_role().expect("a frame over one dimension");
        Cell {
            frame: frame.clone(),
            at: [(role.clone(), at)].into(),
        }
    }

    /// This cell, with another place for each of its own, outermost first.
    pub fn map(&self, place: &dyn Fn(&Place) -> Place) -> Cell {
        let at = self.at.iter();
        Cell {
            frame: self.frame.clone(),
            at: at.map(|(role, at)| (role.clone(), place(at))).collect(),
        }
    }

    pub fn substitute(&self, var: &dyn Fn(&Name) -> Place) -> Cell {
        self.map(&|place| place.substitute(var))
    }

    /// A field of this cell, read from the frame a constructor was given if it only carries it.
    pub fn unfold(self, field: &Name) -> Cell {
        let mut cell = self;
        while let (Some(of), Some(index)) = (cell.frame.given(), cell.frame.own_index())
            && index != field
        {
            let (of, index) = (of.clone(), index.clone());
            cell = if cell.frame.made_from().is_some() {
                Cell::alone(&of, Place::Through(cell.into(), index))
            } else {
                // A Lookup has the coordinates of the frame it was given.
                Cell { frame: of, ..cell }
            };
        }
        cell
    }

    /// The same coordinates in the frame that a Lookup was given.
    fn asking(&self) -> Cell {
        let mut cell = self.clone();
        while let FrameKind::Lookup { of, .. } = cell.frame.kind() {
            cell.frame = of.clone();
        }
        cell
    }

    /// The line that computes a field of the frame. `None` if there are several, or no statement does.
    fn line(&self, field: &Name) -> Option<(Option<&Name>, &Line)> {
        let FrameKind::Index(statement) = self.frame.kind() else {
            return None;
        };
        let output = statement.output(field)?;
        Some((output.aggregator.as_ref(), output.only_line()?))
    }

    /// What a loop that writes to the frame has for each of its variables here. `None` if it writes through
    /// an index field, or this cell may be at `NA`.
    fn vars_of<'a>(&'a self, over: &'a Loop) -> Option<BTreeMap<&'a Name, &'a Place>> {
        let mut vars = BTreeMap::new();
        for (role, to) in &over.to {
            let (Subscript::Var(var), at) = (to, &self.at[role]) else {
                return None;
            };
            at.filtered()?;
            vars.insert(var, at);
        }
        Some(vars)
    }

    /// A field of this cell, read from where it was computed if the frames between only copy it.
    pub fn source(self, field: &Name) -> (Cell, Name) {
        self.source_if(field, &|_| true)
    }

    /// The same, but a copy of what a Lookup finds is where that was computed.
    pub fn found(self, field: &Name) -> (Cell, Name) {
        self.source_if(field, &|from| {
            let mut at = from.at.values();
            at.all(|at| at.source().filtered().is_some())
        })
    }

    /// Copies are followed if what they read passes, where the places are those of the copying
    /// statement.
    fn source_if(self, field: &Name, follows: &dyn Fn(&Cell) -> bool) -> (Cell, Name) {
        let cell = self.map(&Place::source).unfold(field);
        if let Some((None, Line { over, value })) = cell.line(field)
            && let Some(vars) = cell.vars_of(over)
            && let Body::Term(term) = value
            && let TypedKind::Field(read) = term.args[0].kind()
            && let from = Cell::of(over, &read.input)
            && follows(&from)
        {
            return from
                .substitute(&|var| vars[var].clone())
                .source_if(&read.field, follows);
        }
        (cell, field.clone())
    }

    /// The field of the key of `frame`'s one dimension whose values a field has. It can have another name,
    /// and a computed field can have the name and other values.
    pub fn key_in(frame: &Frame, field: &Name) -> Option<Name> {
        let here = Cell::alone(frame, Place::Var(THIS.into()));
        let source = here.source(field);
        let (from, name) = &source;
        let is_key = match from.frame.kind() {
            FrameKind::Read { .. } | FrameKind::Points | FrameKind::Group { .. } => {
                from.frame.key_names().contains(name)
            }
            _ => false,
        };
        // Then along the filters and sorts from there to here, each of which has a dimension of its own.
        let mut held = is_key.then(|| name.clone());
        let mut at = from.at.values().next()?;
        while let Place::Through(cell, index) = at {
            let maker = cell.maker(index)?;
            match maker.kind() {
                FrameKind::Filter { .. } => {}
                FrameKind::Sort { of, by, .. } => {
                    let sorted = |name: &Name| Cell::alone(of, at.clone()).source(name) == source;
                    // What the key calls it, which a pass keeps when it sorts by another field.
                    let place = by.iter().position(sorted);
                    held = place.map(|i| maker.key_names()[i].clone());
                }
                _ => return None,
            }
            at = cell.at.values().next()?;
        }
        held
    }

    /// The constructor that made an index field which the frame may only carry.
    fn maker(&self, index: &Name) -> Option<&Frame> {
        let mut frame = &self.frame;
        while frame.own_index().is_some_and(|own| own != index) {
            frame = frame.given()?;
        }
        Some(frame)
    }

    /// Of the frames this one is computed from, the one over the fewest dimensions that is read at
    /// every coordinate of a variable. `None` if this one is not either.
    pub fn lister(&self, var: &Name) -> Option<Cell> {
        let here = |cell: &&Cell| cell.at.values().any(|at| *at == Place::Var(var.clone()));
        let below = |cell: &Cell| {
            let FrameKind::Index(statement) = cell.frame.kind() else {
                return None;
            };
            let of_loop = |over: &Loop| {
                let vars = cell.vars_of(over)?;
                let (inner, _) = vars
                    .iter()
                    .find(|(_, at)| ***at == Place::Var(var.clone()))?;
                let inputs = over.inputs.iter();
                let lister = inputs
                    .filter_map(|input| Cell::of(over, &input.name).lister(inner))
                    .filter(|cell| cell.vars().iter().all(|var| vars.contains_key(var)))
                    .min_by_key(|cell| cell.at.len())?;
                Some(lister.substitute(&|var| vars[var].clone()))
            };
            let listers = statement.loops().filter_map(of_loop);
            listers.min_by_key(|cell| cell.at.len())
        };
        self.all()
            .into_iter()
            .filter(here)
            .map(|cell| {
                let cell = cell.asking();
                below(&cell).unwrap_or(cell)
            })
            .min_by_key(|cell| cell.at.len())
    }

    /// The variables that decide where it is.
    pub fn vars(&self) -> Vec<&Name> {
        let places = self.all().into_iter().flat_map(|cell| cell.at.values());
        let vars = places.filter_map(|place| match place {
            Place::Var(var) => Some(var),
            Place::Through(..) => None,
        });
        vars.collect()
    }

    /// This cell and those its places go through.
    pub fn all(&self) -> Vec<&Cell> {
        let through = self.at.values().flat_map(Place::cells);
        [self].into_iter().chain(through).collect()
    }
}

impl Place {
    pub fn of(over: &Loop, subscript: &Subscript) -> Place {
        match subscript {
            Subscript::Var(var) => Place::Var(var.clone()),
            Subscript::Through(field) => {
                Place::Through(Cell::of(over, &field.input).into(), field.field.clone())
            }
        }
    }

    pub fn substitute(&self, var: &dyn Fn(&Name) -> Place) -> Place {
        match self {
            Place::Var(name) => var(name),
            Place::Through(cell, field) => {
                Place::Through(cell.substitute(var).into(), field.clone())
            }
        }
    }

    /// The variable this place comes from, if there is nothing but filters and sorts on the way. The
    /// place is then never `NA`.
    pub fn filtered(&self) -> Option<&Name> {
        match self {
            Place::Var(var) => Some(var),
            Place::Through(cell, field) => {
                // The index field of a Lookup can be `NA`.
                cell.maker(field)?.made_from()?;
                cell.at.values().next()?.filtered()
            }
        }
    }

    /// The same place, with copies of index fields taken out.
    pub fn source(&self) -> Place {
        let Place::Through(cell, field) = self else {
            return self.clone();
        };
        let cell = cell.map(&Place::source).unfold(field);
        if let Some((_, Line { over, value })) = cell.line(field)
            && let Some(vars) = cell.vars_of(over)
            && let Body::Index(at) = value
        {
            let from = Place::of(over, at);
            return from.substitute(&|var| vars[var].clone()).source();
        }
        Place::Through(cell.into(), field.clone())
    }

    /// The variables that decide which it is.
    pub fn vars(&self) -> Vec<&Name> {
        match self {
            Place::Var(var) => vec![var],
            Place::Through(cell, _) => cell.vars(),
        }
    }

    fn cells(&self) -> Vec<&Cell> {
        match self {
            Place::Var(_) => vec![],
            Place::Through(cell, _) => cell.all(),
        }
    }
}

impl fmt::Display for Place {
    /// `up[r1]`, where a frame has no name to print.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::Var(var) => write!(f, "{var}"),
            Place::Through(cell, field) => {
                let at: Vec<String> = cell.at.values().map(ToString::to_string).collect();
                write!(f, "{field}[{}]", at.join(", "))
            }
        }
    }
}

/// How a frame is rebuilt. Everything here is about the frames as they were, but `frame`.
pub(crate) struct Rewrite<'a> {
    pub keeps: &'a dyn Fn(&Name) -> bool,
    pub over: &'a dyn Fn(&Name, &Dimension) -> Dimension,
    /// Where a field is read.
    pub read: &'a dyn Fn(Cell, &Name) -> (Cell, Name),
    /// Where a coordinate is found.
    pub place: &'a dyn Fn(&Place) -> Place,
    /// Where a value is written.
    pub to: &'a dyn Fn(&Place) -> Place,
    /// What is read for the coordinates of a variable alone, given what was.
    pub list: &'a dyn Fn(Cell, &Name) -> Cell,
    /// What a frame has become.
    pub frame: &'a dyn Fn(&Frame) -> Frame,
}

/// The inputs of a loop that is being built.
struct Draft<'a> {
    by: &'a Rewrite<'a>,
    inputs: RefCell<Vec<Input>>,
}

impl Draft<'_> {
    fn input(&self, cell: &Cell) -> Name {
        let at = cell.at.iter();
        let at: BTreeMap<Name, Subscript> = at
            .map(|(role, at)| (role.clone(), self.subscript(at)))
            .collect();
        let frame = (self.by.frame)(&cell.frame);
        let mut inputs = self.inputs.borrow_mut();
        let known = inputs
            .iter()
            .find(|input| input.frame == frame && input.at == at);
        if let Some(input) = known {
            return input.name.clone();
        }
        let name = Name::from(format!("i{}", inputs.len()));
        inputs.push(Input {
            name: name.clone(),
            frame,
            at,
        });
        name
    }

    fn subscript(&self, place: &Place) -> Subscript {
        match place {
            Place::Var(var) => Subscript::Var(var.clone()),
            Place::Through(cell, field) => Subscript::Through(FieldRef {
                input: self.input(cell),
                field: field.clone(),
            }),
        }
    }

    /// Whether an input is read at every coordinate of the variable.
    fn lists(&self, var: &Name) -> bool {
        let inputs = self.inputs.borrow();
        let mut at = inputs.iter().flat_map(|input| input.at.values());
        at.any(|at| *at == Subscript::Var(var.clone()))
    }

    fn list(&self, over: &Loop, var: &Name) {
        let listed = |input: &&Input| {
            let mut at = input.at.values();
            at.any(|at| *at == Subscript::Var(var.clone()))
        };
        let inputs = over.inputs.iter().filter(listed);
        let input = inputs.min_by_key(|input| input.at.len());
        let input = input.expect("the type checker found an input that lists it");
        self.input(&(self.by.list)(Cell::of(over, &input.name), var));
    }
}

/// A loop, rebuilt with the value of a line if there is one. An input that nothing is read from is left out,
/// unless no other lists the coordinates of a variable.
pub(crate) fn rebuild_line(
    over: &Loop,
    value: Option<&Body>,
    by: &Rewrite,
) -> (Loop, Option<Body<Expr>>) {
    let draft = Draft {
        by,
        inputs: RefCell::default(),
    };
    let read = |field: &FieldRef| {
        let (cell, name) = (by.read)(Cell::of(over, &field.input), &field.field);
        FieldRef {
            input: draft.input(&cell),
            field: name,
        }
    };
    let value = value.map(|value| match value {
        Body::Term(term) => Body::Term(Term {
            args: term.args.iter().map(|arg| arg.rename(&read)).collect(),
            weight: term.weight.as_ref().map(|weight| weight.rename(&read)),
            measure: term.measure.clone(),
        }),
        Body::Index(at) => Body::Index(draft.subscript(&(by.place)(&Place::of(over, at)))),
    });
    let to = over.to.iter();
    let to = to
        .map(|(role, at)| {
            let at = (by.to)(&Place::of(over, at));
            (role.clone(), draft.subscript(&at))
        })
        .collect();
    for (var, _) in &over.vars {
        if !draft.lists(var) {
            draft.list(over, var);
        }
    }
    let vars = over.vars.iter();
    let over = Loop {
        vars: vars
            .map(|(var, dimension)| (var.clone(), (by.over)(var, dimension)))
            .collect(),
        inputs: draft.inputs.into_inner(),
        clauses: over.clauses.clone(),
        to,
    };
    (over, value)
}

/// What a loop, with the value of a line if there is one, becomes.
pub(crate) type RebuildLine<'a> = dyn Fn(&Loop, Option<&Body>) -> (Loop, Option<Body<Expr>>) + 'a;

/// The frame of a statement with the fields that are kept, where each line is rebuilt.
pub(crate) fn rebuild_lines(
    statement: &Statement,
    keeps: &dyn Fn(&Name) -> bool,
    line: &RebuildLine,
) -> Result<Frame, FrameError> {
    let kept = statement
        .outputs
        .iter()
        .filter(|output| keeps(&output.name));
    let outputs = kept.map(|output| {
        let lines = output.lines.iter().map(|of| {
            let (over, value) = line(&of.over, Some(&of.value));
            let value = value.expect("a line has a value");
            Line { over, value }
        });
        let mut new = Output {
            name: output.name.clone(),
            aggregator: output.aggregator.clone(),
            lines: lines.collect(),
        };
        // Each value may now be known to be alone in its cell. To count one thing is an error, since a
        // person who writes it left something out, so the same number is written as a sum.
        if let [Line { over, value }] = new.lines.as_mut_slice()
            && let Body::Term(term) = value
            && new.aggregator.as_deref() == Some("count")
            && over.is_each()
        {
            new.aggregator = Some("sum".into());
            term.args = vec![Expr::Literal(HailType::Int64, Value::Int64(1))];
        }
        new
    });
    let outputs: Vec<Output<Expr>> = outputs.collect();
    let bare = outputs.is_empty().then(|| {
        let mut loops = statement.loops();
        line(loops.next().expect("the type checker found one"), None).0
    });
    Frame::index(Statement { outputs, bare })
}

/// The same, where every line is rebuilt in one way.
pub(crate) fn rebuild(statement: &Statement, by: &Rewrite) -> Result<Frame, FrameError> {
    rebuild_lines(statement, by.keeps, &|over, value| {
        rebuild_line(over, value, by)
    })
}

/// What a constructor made, rebuilt on the same dimension. If it `moves`, it is made from the frame that
/// has the fields it reads, or from one with just those fields if they are in several.
pub(crate) fn rebuild_made(frame: &Frame, moves: bool, by: &Rewrite) -> Result<Frame, FrameError> {
    let of = frame.given().expect("a constructor's");
    let has_index = |new: &Frame| {
        frame
            .own_index()
            .is_some_and(|own| new.field(own).is_some())
    };
    let remade = |new: &Frame, name: &dyn Fn(&Name) -> Name| match frame.kind() {
        FrameKind::Filter { keep, .. } => {
            let keep = keep.rename(&|field| FieldRef::new(THIS, &name(&field.field)));
            frame.filter_from(new, &keep)
        }
        FrameKind::Sort { by, .. } => {
            let by: Vec<Name> = by.iter().map(name).collect();
            frame.sort_from(new, &by)
        }
        // Its fields are read by their names.
        FrameKind::Group { .. } => frame.group_from(new),
        FrameKind::Lookup { at, into, .. } => {
            let at: Vec<Name> = at.iter().map(name).collect();
            frame.lookup_from(new, &at, &(by.frame)(into))
        }
        FrameKind::Read { .. } | FrameKind::Points | FrameKind::Index(_) => {
            unreachable!("no constructor made it")
        }
        FrameKind::Elements { .. } => unreachable!("{NO_RAGGED}"),
        FrameKind::Blocks { .. } | FrameKind::BlockOf { .. } => unreachable!("{NO_BLOCKS}"),
    };
    let same = (by.frame)(of);
    // A filter below may have moved, and carry a field with this name now. Then nothing reads what
    // this one carries either.
    if !moves && !has_index(&same) {
        return remade(&same, &Name::clone);
    }
    let (role, over) = of.only_role()?;
    let at = Cell::alone(of, Place::Var(role.clone()));
    let mut reads: Vec<Name> = Vec::new();
    for field in frame.made_by() {
        if !reads.contains(&field) {
            reads.push(field);
        }
    }
    let source = |field: &Name| (by.read)(at.clone(), field);
    let from = match reads.first() {
        Some(field) => source(field).0,
        None => (by.list)(at.clone(), role),
    };
    let new = (by.frame)(&from.frame);
    let is_whole = from.at == at.at && !has_index(&new);
    let renames = |field: &Name| source(field).1 != *field;
    let keeps_names =
        !matches!(frame.kind(), FrameKind::Group { .. }) || !reads.iter().any(renames);
    if is_whole && keeps_names && reads.iter().all(|field| source(field).0 == from) {
        return remade(&new, &|field| source(field).1);
    }
    let copy = |field: &Name| {
        let value = Body::Term(Term::value(Expr::field(THIS, field)));
        (field.clone(), None, value)
    };
    let to: BTreeMap<_, _> = [(role.clone(), Subscript::Var(role.clone()))].into();
    let here = Loop {
        vars: vec![(role.clone(), over.clone())],
        inputs: vec![Input {
            name: THIS.into(),
            frame: of.clone(),
            at: to.clone(),
        }],
        clauses: vec![],
        to,
    };
    let fields = Frame::index(Statement::over(here, reads.iter().map(copy).collect()))?;
    let FrameKind::Index(statement) = fields.kind() else {
        unreachable!("it was made from a statement")
    };
    remade(&rebuild(statement, by)?, &Name::clone)
}
