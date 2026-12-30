//! A naive evaluator for the frame IR, which defines the right answer.
//!
//! A statement is evaluated as it is written: loop over every combination of its variables, evaluate
//! the body, and keep or combine. Expressions go through [`expr::eval`] one combination at a time,
//! and aggregators are updated one value at a time. So this shares scalar functions and aggregators
//! with production, and nothing else.
//!
//! A coordinate is a place in its dimension's order, counting from 0. That is this module's choice:
//! the IR promises nothing about what a coordinate is. A continuous dimension has a coordinate for each
//! of its points, so its domain has to be small.
//!
//! Where a dimension is cut into blocks is an input, so that what a frame means can be compared for several.

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use crate::aggregators::{self, AggError, GroupedState, Groups};
use crate::expr::{self, EvalError, TypedExpr};
use crate::frames::{
    self, Action, Body, Branch, Dimension, Domain, ELEMENT, FieldType, Frame, FrameKind, Header,
    Match, POSITION, Parents, SourceId, Statement, Subscript, THIS,
};
use crate::types::{HailType, Name, Value, call, from_arrow, to_arrow};

/// A frame with the value of each field at every combination of coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelFrame {
    /// The number of coordinates of each role's dimension, but for the ragged ones.
    pub extents: BTreeMap<Name, usize>,
    /// For each ragged role, where its coordinates start for each combination of those of the roles before it,
    /// and where the last of them end. These come after the others, in the order of their names, but each
    /// after those that its parents are at.
    pub ragged: Vec<(Name, Vec<usize>)>,
    /// The cells of each field. The coordinate of the last role varies fastest, with those of `extents` in the
    /// order of their names.
    pub fields: BTreeMap<Name, ModelField>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelField {
    Values(Vec<Value>),
    /// The coordinates an index field holds. `None` is `NA`.
    Index(Vec<Option<usize>>),
}

/// What an expression that raises evaluates to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnError {
    Raise,
    /// A value of the expression's type that depends on the seed. If two seeds give the same result,
    /// no failed value was observed.
    Substitute(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error(transparent)]
    Raised(#[from] EvalError),
    #[error(transparent)]
    Aggregator(#[from] AggError),
    /// The data given for a source is not what the action says it reads.
    #[error("the data of {frame} is wrong: {problem}")]
    BadSource { frame: Name, problem: String },
    #[error("the intervals from {} and from {} overlap", .0.0, .0.1)]
    Overlap(Box<(Value, Value)>),
    /// A call that holds coordinates has a number that counts to none.
    #[error("{field} has {call}, and there are {extent} of {counted}")]
    NoCoordinate {
        field: Name,
        call: Value,
        counted: Name,
        extent: usize,
    },
}

/// Where each block but the first starts, for a dimension, the blocks it is cut into, and the number of
/// coordinates it has. The places rise, and a block can be empty. Dimensions with the same blocks have to
/// be cut into as many.
pub type Split<'a> = &'a dyn Fn(&Dimension, &Dimension, usize) -> Vec<usize>;

/// Evaluate an action. `source` gives the stored frames it reads. What is cut into blocks is one block.
pub fn eval(
    action: &Action,
    source: &dyn Fn(&SourceId, &Name) -> ModelFrame,
    on_error: OnError,
) -> Result<ModelFrame, ModelError> {
    eval_in_blocks(action, source, &|_, _, _| vec![], on_error)
}

/// Evaluate an action, with the blocks that `split` gives.
///
/// # Panics
///
/// If `split` gives what are not places in order, or other numbers of blocks for the same ones.
pub fn eval_in_blocks(
    action: &Action,
    source: &dyn Fn(&SourceId, &Name) -> ModelFrame,
    split: Split<'_>,
    on_error: OnError,
) -> Result<ModelFrame, ModelError> {
    let mut evaluator = Evaluator {
        source,
        split,
        on_error,
        failures: Cell::new(0),
        extents: HashMap::new(),
        ragged: HashMap::new(),
        frames: HashMap::new(),
    };
    for frame in action.frames() {
        let evaluated = evaluator.frame(frame)?;
        for (role, extent) in &evaluated.extents {
            let dimension = frame.roles()[role].clone();
            evaluator.extents.insert(dimension, *extent);
        }
        if let FrameKind::Read { .. } | FrameKind::Elements { .. } = frame.kind() {
            for (dimension, parents, extent) in evaluator.lists(frame, &evaluated) {
                let lists = evaluator.ragged.entry(dimension).or_default();
                lists.insert(parents, extent);
            }
        }
        let calls = evaluator.check_calls(frame, &evaluated);
        if let FrameKind::Read { name, .. } = frame.kind() {
            let checked = evaluator.check_listed(frame);
            let checked = checked.and(calls.map_err(|error| error.to_string()));
            checked.map_err(|problem| ModelError::BadSource {
                frame: name.clone(),
                problem,
            })?;
        } else {
            calls?;
        }
        evaluator.frames.insert(frame.clone(), evaluated);
    }
    let Action::Collect(frame) = action;
    Ok(evaluator
        .frames
        .remove(frame)
        .expect("the action's frame is its last"))
}

fn length(domain: &Domain) -> usize {
    usize::try_from(domain.length).expect("a length is not negative")
}

fn points(frame: &Frame) -> ModelFrame {
    let (role, dimension) = frame.only_role().expect("it is over the points");
    let domain = dimension.domain().expect("a continuous dimension");
    let points = ModelField::Values((1..=domain.length).map(Value::Int32).collect());
    let key = frame.fields().map(|(name, _)| name.clone());
    ModelFrame {
        extents: [(role.clone(), length(domain))].into(),
        ragged: vec![],
        fields: key.map(|name| (name, points.clone())).collect(),
    }
}

/// Whether an interval, which is where it starts and where it ends, contains a value.
fn contains(interval: &[Value], value: &Value) -> bool {
    let [start, end] = interval else {
        unreachable!("the type checker found two fields")
    };
    let has_ends = *start != Value::NA && *end != Value::NA;
    has_ends && start.sort_order(value).is_le() && value.sort_order(end).is_lt()
}

/// Intervals in the order of where they start. One that contains nothing overlaps no other.
fn check_disjoint(intervals: &[Vec<Value>]) -> Result<(), ModelError> {
    let intervals = intervals.iter().filter(|key| contains(key, &key[0]));
    let intervals: Vec<_> = intervals.collect();
    let overlap = |pair: &&[&Vec<Value>]| contains(pair[0], &pair[1][0]);
    match intervals.windows(2).find(overlap) {
        Some(pair) => Err(ModelError::Overlap(Box::new((
            pair[0][0].clone(),
            pair[1][0].clone(),
        )))),
        None => Ok(()),
    }
}

/// The numbers in a packed call.
fn numbers(call: i32) -> impl Iterator<Item = usize> {
    call::alleles(call).map(|number| number as usize)
}

struct Evaluator<'a> {
    source: &'a dyn Fn(&SourceId, &Name) -> ModelFrame,
    split: Split<'a>,
    on_error: OnError,
    /// How many expressions have raised, so that each gets a value of its own.
    failures: Cell<u64>,
    /// The number of coordinates of each dimension met so far, but for the ragged ones.
    extents: HashMap<Dimension, usize>,
    /// The same for each ragged one, for each combination of coordinates of its parents.
    ragged: HashMap<Dimension, HashMap<Vec<usize>, usize>>,
    frames: HashMap<Frame, ModelFrame>,
}

/// A coordinate for each index variable of a branch, or for each role of a frame.
type Place<'a> = BTreeMap<&'a Name, usize>;

impl Evaluator<'_> {
    fn frame(&self, frame: &Frame) -> Result<ModelFrame, ModelError> {
        match frame.kind() {
            FrameKind::Read { source, name, .. } => {
                let read = (self.source)(source, name);
                self.check_source(frame, &read)
                    .map_err(|problem| ModelError::BadSource {
                        frame: name.clone(),
                        problem,
                    })?;
                Ok(read)
            }
            FrameKind::Points => Ok(points(frame)),
            FrameKind::Filter { of, keep, index } => self.filter(of, keep, index),
            FrameKind::Sort { of, by, index } => Ok(self.sort(of, by, index)),
            FrameKind::Group { of, by } => Ok(self.group(of, by)),
            FrameKind::Elements { of, field } => Ok(self.elements(frame, of, field)),
            FrameKind::Lookup {
                of,
                at,
                into,
                index,
                matches,
            } if *matches == Match::Number => {
                // They are the same calls, and are checked for what they hold.
                let mut found = self.frames[of].clone();
                let calls = found.fields[&at[0]].clone();
                found.fields.insert(index.clone(), calls);
                Ok(found)
            }
            FrameKind::Lookup {
                of,
                at,
                into,
                index,
                matches,
            } => self.lookup(of, at, into, index, *matches),
            FrameKind::Blocks { of } => {
                let (role, blocks) = frame.only_role().expect("it is over the blocks");
                let count = self.starts(of, blocks).len() + 1;
                let known = self.extents.get(blocks).copied().unwrap_or(count);
                assert_eq!(count, known, "two grids have the same blocks");
                let numbers = (0..count).map(|i| Value::Int64(i as i64));
                let numbers = ModelField::Values(numbers.collect());
                let fields = frame.fields();
                Ok(ModelFrame {
                    extents: [(role.clone(), count)].into(),
                    ragged: vec![],
                    fields: fields
                        .map(|(name, _)| (name.clone(), numbers.clone()))
                        .collect(),
                })
            }
            FrameKind::BlockOf { of, into, index } => {
                let (_, blocks) = into.only_role().expect("it is over the blocks");
                let starts = self.starts(of, blocks);
                let mut members = self.frames[of].clone();
                let block = |place: usize| Some(starts.partition_point(|start| *start <= place));
                let block_of = (0..members.cells()).map(block).collect();
                let block_of = ModelField::Index(block_of);
                members.fields.insert(index.clone(), block_of);
                Ok(members)
            }
            FrameKind::Index(statement) => self.statement(frame, statement),
        }
    }

    /// Where the blocks start that the dimension of a frame is cut into, but the first.
    fn starts(&self, of: &Frame, blocks: &Dimension) -> Vec<usize> {
        let (_, flat) = of.only_role().expect("one dimension is cut");
        let count = self.frames[of].cells();
        let starts = (self.split)(flat, blocks, count);
        let is_split = starts.is_sorted() && starts.iter().all(|start| *start <= count);
        assert!(is_split, "{starts:?} do not cut {count} coordinates");
        starts
    }

    fn check_source(&self, frame: &Frame, read: &ModelFrame) -> Result<(), String> {
        let ragged = read.ragged.iter().map(|(role, _)| role);
        if !read
            .extents
            .keys()
            .chain(ragged)
            .eq(frame.header().in_order())
        {
            return Err(format!("it does not have the roles of {frame} in order"));
        }
        for (role, extent) in &read.extents {
            let (dimension, extent) = (&frame.roles()[role], *extent);
            let known = match dimension.domain() {
                Some(domain) => Some(length(domain)),
                None => self.extents.get(dimension).copied(),
            };
            let known = known.unwrap_or(extent);
            if extent != known {
                return Err(format!(
                    "{role} has {extent} coordinates, and {known} in another frame"
                ));
            }
        }
        let mut cells: usize = read.extents.values().product();
        for (role, starts) in &read.ragged {
            if starts.len() != cells + 1 || starts[0] != 0 || !starts.is_sorted() {
                return Err(format!("{role} does not have {cells} lists"));
            }
            cells = starts[cells];
        }
        let mut lists = self.ragged.clone();
        for (dimension, parents, extent) in self.lists(frame, read) {
            let known = lists.entry(dimension.clone()).or_default();
            if *known.entry(parents).or_insert(extent) != extent {
                let label = dimension.label();
                return Err(format!("{label} has other coordinates in another place"));
            }
        }
        for (name, ty) in frame.fields() {
            let (FieldType::Value(ty), Some(ModelField::Values(values))) =
                (ty, read.fields.get(name))
            else {
                return Err(format!("it has no values for {name}"));
            };
            if values.len() != cells || !values.iter().all(|value| value.has_type(ty)) {
                return Err(format!("{name} is not {cells} values of type {ty}"));
            }
        }
        Ok(())
    }

    /// Whether it is known how many coordinates a ragged dimension has under each of its parents. A stored
    /// frame that is over something else as well may have no cell that says so.
    fn check_listed(&self, frame: &Frame) -> Result<(), String> {
        for dimension in frame.roles().values().filter(|over| over.is_ragged()) {
            let listed = self.ragged.get(dimension).map_or(0, HashMap::len);
            if listed != self.empty(dimension.header()).cells() {
                let label = dimension.label();
                return Err(format!("{label} is not listed under each of its parents"));
            }
        }
        Ok(())
    }

    fn eval(
        &self,
        expr: &TypedExpr,
        field: &dyn Fn(&expr::FieldRef) -> Value,
    ) -> Result<Value, ModelError> {
        match (expr::eval(expr, field), self.on_error) {
            (Err(_), OnError::Substitute(seed)) => {
                let failure = self.failures.get();
                self.failures.set(failure + 1);
                Ok(substitute(expr.ty(), seed.wrapping_add(failure)))
            }
            (result, _) => Ok(result?),
        }
    }

    fn filter(&self, of: &Frame, keep: &TypedExpr, index: &Name) -> Result<ModelFrame, ModelError> {
        let old = &self.frames[of];
        let mut kept = Vec::new();
        for place in 0..old.cells() {
            let keeps = self.eval(keep, &|field| {
                debug_assert_eq!(field.input.as_ref(), THIS);
                old.value(&field.field, Some(place))
            })?;
            if keeps == Value::Bool(true) {
                kept.push(place);
            }
        }
        Ok(old.taken(&kept, index))
    }

    fn sort(&self, of: &Frame, by: &[Name], index: &Name) -> ModelFrame {
        let old = &self.frames[of];
        let mut places: Vec<usize> = (0..old.cells()).collect();
        // It leaves ties in place.
        places.sort_by(|&a, &b| {
            let orders = by.iter().map(|name| {
                let [a, b] = [a, b].map(|place| old.value(name, Some(place)));
                a.sort_order(&b)
            });
            orders.fold(Ordering::Equal, Ordering::then)
        });
        old.taken(&places, index)
    }

    fn group(&self, of: &Frame, by: &[Name]) -> ModelFrame {
        let old = &self.frames[of];
        let rows = 0..old.cells();
        let mut groups: Vec<Vec<Value>> = rows.map(|place| old.values(by, place)).collect();
        groups.sort_by(|a, b| {
            let orders = a.iter().zip(b).map(|(a, b)| a.sort_order(b));
            orders.fold(Ordering::Equal, Ordering::then)
        });
        groups.dedup();
        let field = |i: usize| groups.iter().map(|group| group[i].clone()).collect();
        let fields = by.iter().enumerate();
        ModelFrame {
            extents: old
                .extents
                .keys()
                .map(|role| (role.clone(), groups.len()))
                .collect(),
            ragged: vec![],
            fields: fields
                .map(|(i, name)| (name.clone(), ModelField::Values(field(i))))
                .collect(),
        }
    }

    fn elements(&self, frame: &Frame, of: &Frame, field: &Name) -> ModelFrame {
        let old = &self.frames[of];
        let (mut starts, mut positions, mut elements) = (vec![0], Vec::new(), Vec::new());
        // The same for the numbers in a call.
        let mut held = Vec::new();
        for cell in 0..old.cells() {
            match old.value(field, Some(cell)) {
                Value::Array(array) => {
                    let places = i32::try_from(array.len()).expect("an array is short");
                    positions.extend((0..places).map(Value::Int32));
                    elements.extend(array);
                }
                Value::Call(call) => held.extend(numbers(call).map(Some)),
                _ => {}
            }
            starts.push(elements.len() + held.len());
        }
        let last = elements.len() + held.len();
        let mut new = frame.roles().keys();
        let role = new.find(|role| !of.roles().contains_key(*role));
        let role = role.expect("it has one more").clone();
        let (mut extents, mut ragged) = (old.extents.clone(), old.ragged.clone());
        if of.roles().is_empty() {
            extents.insert(role, last);
        } else {
            ragged.push((role, starts));
        }
        let values = [(ELEMENT, elements), (POSITION, positions)];
        let values = values.map(|(name, values)| (name.into(), ModelField::Values(values)));
        let fields = match frame.field(ELEMENT) {
            Some(FieldType::Index(_)) => [(ELEMENT.into(), ModelField::Index(held))].into(),
            _ => values.into(),
        };
        ModelFrame {
            extents,
            ragged,
            fields,
        }
    }

    /// Whether the numbers in the calls of a frame that hold coordinates count to one each.
    fn check_calls(&self, frame: &Frame, evaluated: &ModelFrame) -> Result<(), ModelError> {
        for (name, _) in frame.fields() {
            let (Some(held), ModelField::Values(calls)) =
                (frame.held(name), &evaluated.fields[name])
            else {
                continue;
            };
            if frame.own_index().is_some_and(|own| own != name) {
                // It carries them, and they were checked where they are from.
                continue;
            }
            for (place, call) in evaluated.all_places().iter().zip(calls) {
                let Value::Call(packed) = call else { continue };
                let extent = self.extent(&held.into, &held.under, place);
                if numbers(*packed).any(|number| number >= extent) {
                    return Err(ModelError::NoCoordinate {
                        field: name.clone(),
                        call: call.clone(),
                        counted: held.into.label().clone(),
                        extent,
                    });
                }
            }
        }
        Ok(())
    }

    /// How many coordinates each ragged role of a frame has for each combination of its parents.
    fn lists(&self, frame: &Frame, read: &ModelFrame) -> Vec<(Dimension, Vec<usize>, usize)> {
        let mut lists = Vec::new();
        let mut places = read.places();
        for (role, starts) in &read.ragged {
            let parents = &frame.header().under[role];
            let mut inner = Vec::new();
            for (place, start) in places.into_iter().zip(starts.windows(2)) {
                let extent = start[1] - start[0];
                if let Some(parents) = self.parents(parents, &place) {
                    lists.push((frame.roles()[role].clone(), parents, extent));
                }
                inner.extend((0..extent).map(|coordinate| with(&place, role, coordinate)));
            }
            places = inner;
        }
        lists
    }

    /// The coordinates of some parents, or `None` if one is `NA`.
    fn parents(&self, parents: &Parents, place: &Place) -> Option<Vec<usize>> {
        let parents = parents.values();
        parents.map(|parent| self.resolve(parent, place)).collect()
    }

    /// The coordinate that a place is.
    fn resolve(&self, at: &frames::Place, place: &Place) -> Option<usize> {
        match at {
            frames::Place::Var(var) => Some(place[var]),
            frames::Place::Through(cell, field) => {
                let frame = &self.frames[&cell.frame];
                let coordinate = |role: &Name| self.resolve(&cell.at[role], place);
                frame.pointed(field, frame.cell(&coordinate))
            }
        }
    }

    /// The number of coordinates of a dimension where its parents are. An `NA` has none under it.
    fn extent(&self, dimension: &Dimension, parents: &Parents, place: &Place) -> usize {
        if !dimension.is_ragged() {
            return self.extents[dimension];
        }
        let parents = self.parents(parents, place);
        parents.map_or(0, |parents| self.ragged[dimension][&parents])
    }

    /// A frame with the coordinates that the dimensions of a header have, and no fields.
    fn empty(&self, header: &Header) -> ModelFrame {
        let flat = header.roles.iter().filter(|(_, over)| !over.is_ragged());
        let mut empty = ModelFrame {
            extents: flat
                .map(|(role, over)| (role.clone(), self.extents[over]))
                .collect(),
            ragged: vec![],
            fields: BTreeMap::new(),
        };
        if header.under.is_empty() {
            return empty;
        }
        let flat = empty.clone();
        let mut places = flat.places();
        for role in header.in_order().split_off(empty.extents.len()) {
            let (mut starts, mut inner) = (vec![0], Vec::new());
            for place in &places {
                let extent = self.extent(&header.roles[role], &header.under[role], place);
                inner.extend((0..extent).map(|coordinate| with(place, role, coordinate)));
                starts.push(inner.len());
            }
            empty.ragged.push((role.clone(), starts));
            places = inner;
        }
        empty
    }

    fn lookup(
        &self,
        of: &Frame,
        at: &[Name],
        into: &Frame,
        index: &Name,
        matches: Match,
    ) -> Result<ModelFrame, ModelError> {
        let mut found = self.frames[of].clone();
        let table = &self.frames[into];
        let keys: Vec<Vec<Value>> = (0..table.cells())
            .map(|place| table.values(into.key_names(), place))
            .collect();
        if matches == Match::Contains {
            check_disjoint(&keys)?;
        }
        let find = |place: usize| {
            let values = found.values(at, place);
            if matches != Match::Group && values.contains(&Value::NA) {
                return None;
            }
            keys.iter().position(|key| match matches {
                Match::Equal | Match::Group => *key == values,
                Match::Contains => contains(key, &values[0]),
                Match::Number => unreachable!("it finds one for each number"),
            })
        };
        let places = (0..found.cells()).map(find).collect();
        found
            .fields
            .insert(index.clone(), ModelField::Index(places));
        Ok(found)
    }

    fn statement(&self, frame: &Frame, statement: &Statement) -> Result<ModelFrame, ModelError> {
        let mut evaluated = self.empty(frame.header());
        let cells = evaluated.cells();
        let mut outputs: Vec<Output> = (0..statement.outputs.len())
            .map(|output| Output::new(statement, output, cells))
            .collect();
        for branch in &statement.branches {
            let vars = branch.vars.iter().map(|(var, dimension)| {
                let parents = branch.parents(&Subscript::Var(var.clone()));
                (var, dimension, parents)
            });
            let vars: Vec<(&Name, &Dimension, Parents)> = vars.collect();
            self.for_each_place(&vars, &mut Place::new(), &mut |place| {
                // A value written through an index that is `NA` goes nowhere.
                let to = |role: &Name| self.coordinate(branch, place, &branch.to[role]);
                let Some(cell) = evaluated.cell(&to) else {
                    return Ok(());
                };
                let field =
                    |field: &expr::FieldRef| self.read(branch, place, &field.input, &field.field);
                for (output, body) in outputs.iter_mut().zip(&branch.values) {
                    let term = match body {
                        Body::Term(term) => term,
                        Body::Index(subscript) => {
                            output.point(cell, self.coordinate(branch, place, subscript));
                            continue;
                        }
                    };
                    let args = term
                        .args
                        .iter()
                        .map(|arg| self.eval(arg, &field))
                        .collect::<Result<Vec<_>, _>>()?;
                    let weight = match &term.weight {
                        Some(weight) => Some(self.eval(weight, &field)?),
                        None => None,
                    };
                    output.update(cell, args, weight)?;
                }
                Ok(())
            })?;
        }
        evaluated.fields = statement
            .outputs
            .iter()
            .zip(outputs)
            .map(|((name, _), output)| (name.clone(), output.finish(cells)))
            .collect();
        self.check_parents(frame, &evaluated);
        Ok(evaluated)
    }

    /// The type checker says under which parents the coordinates of an index field are.
    fn check_parents(&self, frame: &Frame, evaluated: &ModelFrame) {
        for (name, ty) in frame.fields() {
            let (FieldType::Index(ty), ModelField::Index(places)) = (ty, &evaluated.fields[name])
            else {
                continue;
            };
            if !ty.into.is_ragged() {
                continue;
            }
            let parents = frame.lands_under(name);
            for (place, coordinate) in evaluated.all_places().iter().zip(places) {
                let extent = self.extent(&ty.into, &parents, place);
                let is_there = coordinate.is_none_or(|coordinate| coordinate < extent);
                assert!(is_there, "{name} is under other parents");
            }
        }
    }

    /// Run `body` at every combination of coordinates, the last variable fastest.
    fn for_each_place<'a>(
        &self,
        vars: &[(&'a Name, &Dimension, Parents)],
        place: &mut Place<'a>,
        body: &mut dyn FnMut(&Place<'a>) -> Result<(), ModelError>,
    ) -> Result<(), ModelError> {
        let Some(((var, dimension, parents), rest)) = vars.split_first() else {
            return body(place);
        };
        for coordinate in 0..self.extent(dimension, parents, place) {
            place.insert(var, coordinate);
            self.for_each_place(rest, place, body)?;
        }
        Ok(())
    }

    /// A field of an input at a place, or `NA` if a subscript is `NA`.
    fn read(&self, branch: &Branch, place: &Place, input: &Name, field: &Name) -> Value {
        let (frame, cell) = self.input(branch, place, input);
        frame.value(field, cell)
    }

    fn input(&self, branch: &Branch, place: &Place, input: &Name) -> (&ModelFrame, Option<usize>) {
        let input = branch
            .inputs
            .iter()
            .find(|other| other.name == *input)
            .expect("the type checker found the input");
        let frame = &self.frames[&input.frame];
        let at = |role: &Name| self.coordinate(branch, place, &input.at[role]);
        (frame, frame.cell(&at))
    }

    fn coordinate(&self, branch: &Branch, place: &Place, subscript: &Subscript) -> Option<usize> {
        match subscript {
            Subscript::Var(var) => Some(place[var]),
            Subscript::Through(field) => {
                let (frame, cell) = self.input(branch, place, &field.input);
                frame.pointed(&field.field, cell)
            }
        }
    }
}

impl ModelFrame {
    /// The fields of a frame over one dimension at some of its places, in this order, and an index
    /// field that has the places.
    fn taken(&self, places: &[usize], index: &Name) -> ModelFrame {
        let mut fields: BTreeMap<Name, ModelField> = BTreeMap::new();
        for (name, field) in &self.fields {
            let taken = match field {
                ModelField::Values(values) => {
                    ModelField::Values(places.iter().map(|&old| values[old].clone()).collect())
                }
                ModelField::Index(into) => {
                    ModelField::Index(places.iter().map(|&old| into[old]).collect())
                }
            };
            fields.insert(name.clone(), taken);
        }
        let own = ModelField::Index(places.iter().copied().map(Some).collect());
        fields.insert(index.clone(), own);
        let extents = self.extents.keys();
        ModelFrame {
            extents: extents.map(|role| (role.clone(), places.len())).collect(),
            ragged: vec![],
            fields,
        }
    }

    /// The number of combinations of coordinates.
    pub fn cells(&self) -> usize {
        match self.ragged.last() {
            Some((_, starts)) => *starts.last().expect("where the last list ends"),
            None => self.extents.values().product(),
        }
    }

    /// Which cell is at some coordinates. There is none if one is `NA`.
    fn cell(&self, at: &dyn Fn(&Name) -> Option<usize>) -> Option<usize> {
        let mut extents = self.extents.iter();
        let flat = extents.try_fold(0, |cell, (role, extent)| Some(cell * extent + at(role)?));
        let mut ragged = self.ragged.iter();
        ragged.try_fold(flat?, |cell, (role, starts)| {
            let (coordinate, list) = (at(role)?, starts[cell]..starts[cell + 1]);
            assert!(coordinate < list.len(), "{role} is under other parents");
            Some(list.start + coordinate)
        })
    }

    /// Every combination of the coordinates that are not ragged, in the order of the cells.
    fn places(&self) -> Vec<Place<'_>> {
        let mut places = vec![Place::new()];
        for (role, extent) in &self.extents {
            let inner = places.iter().flat_map(|place| {
                (0..*extent).map(move |coordinate| with(place, role, coordinate))
            });
            places = inner.collect();
        }
        places
    }

    /// Every combination of the coordinates, in the order of the cells.
    fn all_places(&self) -> Vec<Place<'_>> {
        let mut places = self.places();
        for (role, starts) in &self.ragged {
            let lists = places.iter().zip(starts.windows(2));
            let inner = lists.flat_map(|(place, start)| {
                (0..start[1] - start[0]).map(move |coordinate| with(place, role, coordinate))
            });
            places = inner.collect();
        }
        places
    }

    /// The coordinate that an index field holds in a cell.
    fn pointed(&self, field: &Name, cell: Option<usize>) -> Option<usize> {
        match &self.fields[field] {
            ModelField::Index(places) => places[cell?],
            ModelField::Values(_) => unreachable!("the type checker found an index"),
        }
    }

    fn values(&self, fields: &[Name], cell: usize) -> Vec<Value> {
        let fields = fields.iter();
        fields.map(|name| self.value(name, Some(cell))).collect()
    }

    fn value(&self, field: &Name, cell: Option<usize>) -> Value {
        match (&self.fields[field], cell) {
            (_, None) => Value::NA,
            (ModelField::Values(values), Some(cell)) => values[cell].clone(),
            (ModelField::Index(_), _) => {
                unreachable!("the type checker allows no index as a value")
            }
        }
    }
}

/// A place with one more coordinate.
fn with<'a>(place: &Place<'a>, role: &'a Name, coordinate: usize) -> Place<'a> {
    let mut place = place.clone();
    place.insert(role, coordinate);
    place
}

/// The cells of one output while a statement is evaluated.
enum Output {
    /// No aggregator, so at most one value reaches a cell.
    Assigned(Vec<Value>),
    Pointing(Vec<Option<usize>>),
    Combined {
        state: Box<dyn GroupedState>,
        args: Vec<HailType>,
        result: HailType,
        cells: usize,
    },
}

impl Output {
    fn new(statement: &Statement, output: usize, cells: usize) -> Output {
        let term = match &statement.branches[0].values[output] {
            Body::Term(term) => term,
            Body::Index(_) => return Output::Pointing(vec![None; cells]),
        };
        let Some(name) = &statement.outputs[output].1 else {
            return Output::Assigned(vec![Value::NA; cells]);
        };
        let args: Vec<HailType> = term.args.iter().map(|arg| arg.ty().clone()).collect();
        let aggregator =
            aggregators::resolve(name, &args).expect("the type checker found the aggregator");
        Output::Combined {
            state: aggregator.state(),
            args,
            result: aggregator.signature().result.clone(),
            cells,
        }
    }

    fn update(
        &mut self,
        cell: usize,
        values: Vec<Value>,
        weight: Option<Value>,
    ) -> Result<(), ModelError> {
        match self {
            Output::Assigned(cells) => {
                cells[cell] = values.into_iter().next().expect("one value");
            }
            Output::Pointing(_) => unreachable!("an index field is not given values"),
            Output::Combined {
                state, args, cells, ..
            } => {
                let columns: Vec<_> = args
                    .iter()
                    .zip(values)
                    .map(|(ty, value)| to_arrow(ty, &[value]))
                    .collect();
                let weight = weight.map(|weight| {
                    let ty = match &weight {
                        Value::Int64(_) => HailType::Int64,
                        Value::Float64(_) => HailType::Float64,
                        // An `NA` weight of any type is 0.
                        _ => HailType::Bool,
                    };
                    to_arrow(&ty, &[weight])
                });
                state.update(&columns, Groups::Explicit(&[cell]), weight.as_ref(), *cells)?;
            }
        }
        Ok(())
    }

    fn point(&mut self, cell: usize, to: Option<usize>) {
        if let Output::Pointing(cells) = self {
            cells[cell] = to;
        }
    }

    fn finish(self, cells: usize) -> ModelField {
        match self {
            Output::Assigned(values) => ModelField::Values(values),
            Output::Pointing(places) => ModelField::Index(places),
            Output::Combined {
                mut state, result, ..
            } => ModelField::Values(from_arrow(&result, state.finish(cells).as_ref())),
        }
    }
}

/// Some value of a type, for an expression that raised. Two seeds in a row give different values.
fn substitute(ty: &HailType, seed: u64) -> Value {
    let small = i32::from(u8::try_from(seed % 199).expect("below 199"));
    match ty {
        HailType::Bool => Value::Bool(seed.is_multiple_of(2)),
        HailType::Int32 => Value::Int32(small),
        HailType::Int64 => Value::Int64(small.into()),
        #[expect(clippy::cast_precision_loss, reason = "the number is small")]
        HailType::Float32 => Value::Float32(small as f32),
        HailType::Float64 => Value::Float64(small.into()),
        HailType::Str => Value::Str(format!("substitute {seed}").into()),
        // Unphased and diploid, over any alleles.
        HailType::Call => Value::Call(small << 3 | 4),
        HailType::Array(element) => Value::Array(vec![substitute(element, seed)]),
        HailType::Struct(fields) => {
            Value::Struct(fields.iter().map(|(_, ty)| substitute(ty, seed)).collect())
        }
    }
}
