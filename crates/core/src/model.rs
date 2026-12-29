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
    Action, Body, Branch, Dimension, Domain, FieldType, Frame, FrameKind, Match, SourceId,
    Statement, Subscript, THIS,
};
use crate::types::{HailType, Name, Value, from_arrow, to_arrow};

/// A frame with the value of each field at every combination of coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelFrame {
    /// The number of coordinates of each role's dimension.
    pub extents: BTreeMap<Name, usize>,
    /// The cells of each field. The coordinate of the last role, in the order of their names, varies
    /// fastest.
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
        frames: HashMap::new(),
    };
    for frame in action.frames() {
        let evaluated = evaluator.frame(frame)?;
        for (role, dimension) in frame.roles() {
            evaluator
                .extents
                .insert(dimension.clone(), evaluated.extents[role]);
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

struct Evaluator<'a> {
    source: &'a dyn Fn(&SourceId, &Name) -> ModelFrame,
    split: Split<'a>,
    on_error: OnError,
    /// How many expressions have raised, so that each gets a value of its own.
    failures: Cell<u64>,
    /// The number of coordinates of each dimension met so far.
    extents: HashMap<Dimension, usize>,
    frames: HashMap<Frame, ModelFrame>,
}

/// A coordinate for each index variable of a branch.
type Place<'a> = BTreeMap<&'a Name, usize>;

impl Evaluator<'_> {
    fn frame(&self, frame: &Frame) -> Result<ModelFrame, ModelError> {
        match frame.kind() {
            FrameKind::Read { source, name } => {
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
        if !read.extents.keys().eq(frame.roles().keys()) {
            return Err(format!("it has the roles {:?}", read.extents.keys()));
        }
        for (role, dimension) in frame.roles() {
            let extent = read.extents[role];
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
        let cells: usize = read.extents.values().product();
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
            fields: fields
                .map(|(i, name)| (name.clone(), ModelField::Values(field(i))))
                .collect(),
        }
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
            })
        };
        let places = (0..found.cells()).map(find).collect();
        found
            .fields
            .insert(index.clone(), ModelField::Index(places));
        Ok(found)
    }

    fn statement(&self, frame: &Frame, statement: &Statement) -> Result<ModelFrame, ModelError> {
        let extents: BTreeMap<Name, usize> = frame
            .roles()
            .iter()
            .map(|(role, dimension)| (role.clone(), self.extents[dimension]))
            .collect();
        let cells = extents.values().product();
        let mut outputs: Vec<Output> = (0..statement.outputs.len())
            .map(|output| Output::new(statement, output, cells))
            .collect();
        for branch in &statement.branches {
            let vars: Vec<(&Name, usize)> = branch
                .vars
                .iter()
                .map(|(var, dimension)| (var, self.extents[dimension]))
                .collect();
            for_each_place(&vars, &mut |place| {
                // A value written through an index that is `NA` goes nowhere.
                let Some(cell) = self.cell(branch, place, &branch.to, &extents) else {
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
        let fields = statement
            .outputs
            .iter()
            .zip(outputs)
            .map(|((name, _), output)| (name.clone(), output.finish(cells)))
            .collect();
        Ok(ModelFrame { extents, fields })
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
        (frame, self.cell(branch, place, &input.at, &frame.extents))
    }

    /// Which cell of a frame some subscripts name.
    fn cell(
        &self,
        branch: &Branch,
        place: &Place,
        at: &BTreeMap<Name, Subscript>,
        extents: &BTreeMap<Name, usize>,
    ) -> Option<usize> {
        extents.iter().try_fold(0, |cell, (role, extent)| {
            Some(cell * extent + self.coordinate(branch, place, &at[role])?)
        })
    }

    fn coordinate(&self, branch: &Branch, place: &Place, subscript: &Subscript) -> Option<usize> {
        match subscript {
            Subscript::Var(var) => Some(place[var]),
            Subscript::Through(field) => {
                let (frame, cell) = self.input(branch, place, &field.input);
                match &frame.fields[&field.field] {
                    ModelField::Index(places) => cell.and_then(|cell| places[cell]),
                    ModelField::Values(_) => unreachable!("the type checker found an index"),
                }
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
            fields,
        }
    }

    fn cells(&self) -> usize {
        self.extents.values().product()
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

/// Run `body` at every combination of coordinates, the last variable fastest.
fn for_each_place<'a>(
    vars: &[(&'a Name, usize)],
    body: &mut dyn FnMut(&Place<'a>) -> Result<(), ModelError>,
) -> Result<(), ModelError> {
    fn go<'a>(
        vars: &[(&'a Name, usize)],
        place: &mut Place<'a>,
        body: &mut dyn FnMut(&Place<'a>) -> Result<(), ModelError>,
    ) -> Result<(), ModelError> {
        let Some(((var, extent), rest)) = vars.split_first() else {
            return body(place);
        };
        for coordinate in 0..*extent {
            place.insert(var, coordinate);
            go(rest, place, body)?;
        }
        Ok(())
    }
    go(vars, &mut Place::new(), body)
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
