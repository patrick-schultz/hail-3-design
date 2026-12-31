//! The backward pass: reads name only the fields that are used, and a filter is applied as close to
//! them as it usefully can be. It takes unscheduled frames and returns unscheduled frames.
//!
//! Filtering a dataset is a Filter, and a gather through its index field for each frame over the
//! dimension. The pass moves those gathers toward the reads, by computing a frame on the filtered
//! dimension if every reader has it there.
//!
//! Not built yet: a program that has a ragged dimension; pruning inside a column; the rules for a reduce-by, a Lookup and a choice, where a
//! filter stops; weights as filters; where a continuous dimension is sampled.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::frames::{
    Action, Body, Cell, FieldType, Frame, FrameError, FrameKind, Loop, NO_BLOCKS, NO_RAGGED, Place,
    Rewrite, Statement, Subscript, rebuild, rebuild_line, rebuild_lines, rebuild_made,
};
use crate::types::{HailType, Name};

/// # Errors
///
/// If the action has a ragged dimension. Any other is a mistake in this pass, which checks the types of every
/// frame it builds.
pub fn restrict(action: &Action) -> Result<Action, FrameError> {
    if let Some(ragged) = action.ragged() {
        return Err(FrameError::RaggedNotRun(ragged.to_string()));
    }
    let whole = carriers(action);
    let sources = Edit {
        read: &|cell, field| cell.source(field),
        place: &Place::source,
        list: &|cell, var| lister(&cell, var).map(&Place::source),
        // Nothing else reads what a constructor carries any more.
        moves: &|made, _| !whole.contains(made),
        ..Edit::NONE
    };
    let mut action = prune(&sources.apply(action)?)?;
    while let Some(gather) = Gather::find(&action) {
        action = gather.apply(&action)?;
    }
    let whole = carriers(&action);
    let fold = Edit {
        read: &|cell, field| {
            let (cell, field) = cell.source(field);
            (carried(cell), field)
        },
        place: &Place::source,
        list: &|cell, var| lister(&cell, var).map(&Place::source),
        // A frame of copies may have become one filter's fields.
        moves: &|made, of| !whole.contains(made) && are_copies(of),
        ..Edit::NONE
    };
    prune(&fold.apply(&action)?)
}

/// A change to what every frame of an action reads.
struct Edit<'a> {
    keeps: &'a dyn Fn(&Frame, &Name) -> bool,
    read: &'a dyn Fn(Cell, &Name) -> (Cell, Name),
    place: &'a dyn Fn(&Place) -> Place,
    list: &'a dyn Fn(Cell, &Name) -> Cell,
    /// Whether a filter can be made from another frame than the one it has, if nothing reads what it
    /// carries from that one.
    moves: &'a dyn Fn(&Frame, &Frame) -> bool,
}

impl Edit<'_> {
    const NONE: Edit<'static> = Edit {
        keeps: &|_, _| true,
        read: &|cell, field| (cell, field.clone()),
        place: &Place::clone,
        list: &|cell, _| cell,
        moves: &|_, _| false,
    };

    fn apply(&self, action: &Action) -> Result<Action, FrameError> {
        let made = RefCell::new(HashMap::new());
        let Action::Collect(frame) = action;
        Ok(Action::Collect(self.frame(frame, &made)?))
    }

    fn frame(
        &self,
        frame: &Frame,
        made: &RefCell<HashMap<Frame, Frame>>,
    ) -> Result<Frame, FrameError> {
        if let Some(known) = made.borrow().get(frame) {
            return Ok(known.clone());
        }
        // The first failure, since a frame below is rebuilt where no error can be returned.
        let failed = RefCell::new(None);
        let by = Rewrite {
            keeps: &|field| (self.keeps)(frame, field),
            over: &|_, dimension| dimension.clone(),
            read: self.read,
            place: self.place,
            to: self.place,
            list: self.list,
            frame: &|input| {
                self.frame(input, made).unwrap_or_else(|error| {
                    failed.borrow_mut().get_or_insert(error);
                    input.clone()
                })
            },
        };
        let new = match frame.kind() {
            FrameKind::Read { source, name, .. } => {
                let fields = frame.fields().filter(|(name, _)| (self.keeps)(frame, name));
                let fields = fields.filter_map(|(name, ty)| match ty {
                    FieldType::Value(ty) => Some((name.clone(), ty.clone())),
                    FieldType::Index(_) => None,
                });
                let fields: Vec<(Name, HailType)> = fields.collect();
                Frame::read(source, name, frame.roles().clone(), fields)
            }
            FrameKind::Points => Ok(frame.clone()),
            FrameKind::Index(statement) => rebuild(statement, &by),
            FrameKind::Filter { of, .. }
            | FrameKind::Sort { of, .. }
            | FrameKind::Group { of, .. }
            | FrameKind::Lookup { of, .. } => rebuild_made(frame, (self.moves)(frame, of), &by),
            FrameKind::Elements { .. } => unreachable!("{NO_RAGGED}"),
            FrameKind::Blocks { .. } | FrameKind::BlockOf { .. } => unreachable!("{NO_BLOCKS}"),
        };
        if let Some(error) = failed.into_inner() {
            return Err(error);
        }
        let new = new?;
        made.borrow_mut().insert(frame.clone(), new.clone());
        Ok(new)
    }
}

/// Take out every field that nothing reads.
fn prune(action: &Action) -> Result<Action, FrameError> {
    let Action::Collect(result) = action;
    let mut used: HashSet<(Frame, Name)> = result
        .fields()
        .map(|(name, _)| (result.clone(), name.clone()))
        .collect();
    for frame in action.frames().into_iter().rev() {
        let is_used =
            |used: &HashSet<_>, name: &Name| used.contains(&(frame.clone(), name.clone()));
        match frame.kind() {
            FrameKind::Read { .. } | FrameKind::Points => {}
            FrameKind::Filter { of, .. }
            | FrameKind::Sort { of, .. }
            | FrameKind::Group { of, .. }
            | FrameKind::Lookup { of, .. } => {
                let mut read = frame.made_by();
                read.extend(carried_by(frame, &used));
                used.extend(read.into_iter().map(|name| (of.clone(), name)));
                if let FrameKind::Lookup { into, .. } = frame.kind() {
                    let key = into.key_names().iter().cloned();
                    used.extend(key.map(|name| (into.clone(), name)));
                }
            }
            FrameKind::Elements { .. } => unreachable!("{NO_RAGGED}"),
            FrameKind::Blocks { .. } | FrameKind::BlockOf { .. } => unreachable!("{NO_BLOCKS}"),
            FrameKind::Index(statement) => {
                for read in reads(statement, &|name| is_used(&used, name)) {
                    used.insert(read);
                }
            }
        }
    }
    let kept = Edit {
        keeps: &|frame, name| used.contains(&(frame.clone(), name.clone())),
        ..Edit::NONE
    };
    kept.apply(action)
}

/// The fields that a constructor carries, if they are used. A Group has only those it reads.
fn carried_by<'a>(
    frame: &'a Frame,
    used: &'a HashSet<(Frame, Name)>,
) -> impl Iterator<Item = Name> + 'a {
    let index = frame.own_index();
    let names = frame.fields().map(|(name, _)| name);
    let carried = names.filter(move |name| index.is_some_and(|index| *name != index));
    carried
        .filter(|name| used.contains(&(frame.clone(), (*name).clone())))
        .cloned()
}

/// The fields a statement reads for some of its outputs, index fields included.
fn reads(statement: &Statement, output: &dyn Fn(&Name) -> bool) -> Vec<(Frame, Name)> {
    let mut reads = Vec::new();
    let mut add = |over: &Loop, value: Option<&Body>| {
        let frame = |input: &Name| Cell::of(over, input).frame;
        let fields = value.into_iter().flat_map(Body::fields_read);
        reads.extend(fields.map(|field| (frame(&field.input), field.field)));
        let inputs = over.inputs.iter().flat_map(|input| input.at.values());
        for at in inputs.chain(over.to.values()) {
            if let Subscript::Through(field) = at {
                reads.push((frame(&field.input), field.field.clone()));
            }
        }
    };
    let mut is_bare = true;
    for of in statement.outputs.iter().filter(|of| output(&of.name)) {
        is_bare = false;
        for line in &of.lines {
            add(&line.over, Some(&line.value));
        }
    }
    // The coordinates are needed all the same.
    if let (true, Some(over)) = (is_bare, statement.loops().next()) {
        add(over, None);
    }
    reads
}

/// Read from a filter or a sort what it carries, and not through its index field.
fn carried(mut cell: Cell) -> Cell {
    loop {
        let mut places = cell.at.values();
        let (Some(Place::Through(filter, field)), None) = (places.next(), places.next()) else {
            return cell;
        };
        match filter.frame.made_from() {
            Some((of, index)) if index == field && *of == cell.frame => {
                cell = (**filter).clone();
            }
            _ => return cell,
        }
    }
}

/// A computed frame that every reader gathers through the index field of one filter.
struct Gather {
    frame: Frame,
    role: Name,
    filter: Frame,
}

/// The filter a place goes through last, and where it is read.
fn last_filter(place: &Place) -> Option<&Cell> {
    match place {
        Place::Through(cell, field) => match cell.frame.kind() {
            FrameKind::Filter { index, .. } if index == field => Some(cell),
            _ => None,
        },
        Place::Var(_) => None,
    }
}

impl Gather {
    fn find(action: &Action) -> Option<Gather> {
        let Action::Collect(result) = action;
        let frames = action.frames();
        let mut readers: HashMap<Frame, Vec<Cell>> = HashMap::new();
        // Frames that are needed as they are: for the result, or for a constructor.
        let mut whole: HashSet<&Frame> = [result].into();
        for frame in &frames {
            match frame.kind() {
                FrameKind::Read { .. } | FrameKind::Points => {}
                FrameKind::Filter { of, .. }
                | FrameKind::Sort { of, .. }
                | FrameKind::Group { of, .. } => {
                    whole.insert(of);
                }
                FrameKind::Lookup { of, into, .. } => whole.extend([of, into]),
                FrameKind::Elements { .. } => unreachable!("{NO_RAGGED}"),
                FrameKind::Blocks { .. } | FrameKind::BlockOf { .. } => {
                    unreachable!("{NO_BLOCKS}")
                }
                FrameKind::Index(statement) => {
                    for over in statement.loops() {
                        for input in &over.inputs {
                            let cell = Cell::of(over, &input.name);
                            readers.entry(cell.frame.clone()).or_default().push(cell);
                        }
                    }
                }
            }
        }
        // The last one first, since it may then let those it reads move too.
        frames.into_iter().rev().find_map(|frame| {
            if whole.contains(frame) || !is_over_its_variables(frame) {
                return None;
            }
            let readers = &readers[frame];
            frame.roles().keys().find_map(|role| {
                let filter = &last_filter(&readers[0].at[role])?.frame;
                let same = |cell: &Cell| {
                    last_filter(&cell.at[role]).is_some_and(|other| other.frame == *filter)
                };
                readers.iter().all(same).then(|| Gather {
                    frame: frame.clone(),
                    role: role.clone(),
                    filter: filter.clone(),
                })
            })
        })
    }

    fn apply(&self, action: &Action) -> Result<Action, FrameError> {
        let moved = self.moved()?;
        Edit {
            read: &|cell, field| (self.instead(&cell, &moved), field.clone()),
            place: &|place| self.place_instead(place, &moved),
            list: &|cell, _| self.instead(&cell, &moved),
            ..Edit::NONE
        }
        .apply(action)
    }

    /// The frame, computed over the filtered dimension.
    fn moved(&self) -> Result<Frame, FrameError> {
        let (FrameKind::Index(statement), FrameKind::Filter { index, .. }) =
            (self.frame.kind(), self.filter.kind())
        else {
            unreachable!("a computed frame moves through a filter")
        };
        let (_, new) = self.filter.only_role()?;
        rebuild_lines(statement, &|_| true, &|over, value| {
            let Subscript::Var(var) = &over.to[&self.role] else {
                unreachable!("it writes to its own variables")
            };
            // What it read at the old coordinate is now at the one the new coordinate came from.
            let old = |name: &Name| {
                let at = Place::Var(name.clone());
                if name == var {
                    Place::Through(Cell::alone(&self.filter, at).into(), index.clone())
                } else {
                    at
                }
            };
            let by = Rewrite {
                keeps: &|_| true,
                over: &|name, over| {
                    if name == var {
                        new.clone()
                    } else {
                        over.clone()
                    }
                },
                read: &|cell, field| (cell.substitute(&old), field.clone()),
                place: &|place| place.substitute(&old),
                to: &Place::clone,
                list: &|cell, name| {
                    if name == var {
                        Cell::alone(&self.filter, Place::Var(name.clone()))
                    } else {
                        cell.substitute(&old)
                    }
                },
                frame: &Frame::clone,
            };
            rebuild_line(over, value, &by)
        })
    }

    fn instead(&self, cell: &Cell, moved: &Frame) -> Cell {
        let mut cell = cell.map(&|place| self.place_instead(place, moved));
        if cell.frame == self.frame {
            let filter = last_filter(&cell.at[&self.role]).expect("every reader gathers");
            let at = filter.at.values().next().expect("one dimension").clone();
            cell.at.insert(self.role.clone(), at);
            cell.frame = moved.clone();
        }
        cell
    }

    fn place_instead(&self, place: &Place, moved: &Frame) -> Place {
        match place {
            Place::Var(_) => place.clone(),
            Place::Through(cell, field) => {
                Place::Through(self.instead(cell, moved).into(), field.clone())
            }
        }
    }
}

fn lister(cell: &Cell, var: &Name) -> Cell {
    cell.lister(var).expect("the cell lists it")
}

/// The constructors that carry fields to the result, or a key to a Lookup.
fn carriers(action: &Action) -> HashSet<Frame> {
    let Action::Collect(result) = action;
    let frames = action.frames().into_iter();
    let asked = frames.filter_map(|frame| match frame.kind() {
        FrameKind::Lookup { into, .. } => Some(into),
        _ => None,
    });
    let mut carriers = HashSet::new();
    for mut frame in asked.chain([result]) {
        while let (Some(of), Some(_)) = (frame.given(), frame.own_index()) {
            carriers.insert(frame.clone());
            frame = of;
        }
    }
    carriers
}

/// Whether the fields of a frame are copies, or a constructor carries copies. That one moves to where
/// they are from, which can have other names for them, so one that is made from it has to move too.
fn are_copies(frame: &Frame) -> bool {
    let FrameKind::Index(statement) = frame.kind() else {
        return frame.given().is_some_and(are_copies);
    };
    let mut outputs = statement.outputs.iter();
    outputs.all(|output| {
        let (role, _) = frame.only_role().expect("what a filter is made from");
        let cell = Cell::alone(frame, Place::Var(role.clone()));
        cell.source(&output.name).0.frame != *frame
    })
}

/// Whether each field of a frame is computed by one line, and that writes to its own variables.
fn is_over_its_variables(frame: &Frame) -> bool {
    let FrameKind::Index(statement) = frame.kind() else {
        return false;
    };
    let is_var = |at: &Subscript| matches!(at, Subscript::Var(_));
    let mut lines = statement.outputs.iter().map(|output| output.lines.len());
    let mut loops = statement.loops();
    lines.all(|lines| lines == 1) && loops.all(|over| over.to.values().all(is_var))
}
