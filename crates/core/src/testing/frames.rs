//! Statements written by hand in little space, a small dataset, and generated programs over it.

use std::collections::BTreeMap;

use crate::expr::{Expr, FieldRef, TypedExpr};
use crate::frames::{
    Action, Body, Clause, Dimension, DimensionKind, Domain, FieldType, Frame, FrameKind, Input,
    Key, Line, Loop, Output, ScheduledAction, SourceId, Statement, StoredFrame, Subscript, THIS,
    Term,
};
use crate::hail2::{COVERED, PRESENT};
use crate::layout::{Coord, Layout, Level, Rows, Stored, StoredField};
use crate::model::{ModelField, ModelFrame};
use crate::schedule::{Metadata, stored_frame};
use crate::types::{HailType, Name, Value, call, key_order};

use super::exprs::{self, Shape};
use super::{Choices, values};

pub fn var(name: &str) -> Subscript {
    Subscript::Var(name.into())
}

/// An index field of an input, as a subscript.
pub fn through(input: &str, field: &str) -> Subscript {
    Subscript::Through(FieldRef::new(input, field))
}

pub fn at<const N: usize>(subscripts: [(&str, Subscript); N]) -> BTreeMap<Name, Subscript> {
    subscripts
        .into_iter()
        .map(|(role, subscript)| (role.into(), subscript))
        .collect()
}

pub fn input<const N: usize>(name: &str, frame: &Frame, on: [(&str, Subscript); N]) -> Input {
    Input {
        name: name.into(),
        frame: frame.clone(),
        at: at(on),
    }
}

/// The dimension of one role of a frame.
pub fn dimension(frame: &Frame, role: &str) -> Dimension {
    frame.roles()[role].clone()
}

/// A statement with a line for each output, all over one loop. A variable that `to` does not use is reduced, in the order given.
pub fn statement<const V: usize, const O: usize>(
    vars: [(&str, Dimension); V],
    inputs: Vec<Input>,
    to: BTreeMap<Name, Subscript>,
    outputs: [(&str, Option<&str>, Body<Expr>); O],
) -> Statement<Expr> {
    let clauses = vars
        .iter()
        .filter(|(name, _)| !to.values().any(|at| uses(&inputs, at, name)))
        .map(|(name, _)| ((*name).into(), Clause::Reduce))
        .collect();
    let over = Loop {
        vars: vars
            .into_iter()
            .map(|(name, dimension)| (name.into(), dimension))
            .collect(),
        inputs,
        clauses,
        to,
    };
    let outputs = outputs.into_iter();
    let outputs = outputs.map(|(name, by, term)| (name.into(), by.map(Name::from), term));
    Statement::over(over, outputs.collect())
}

fn uses(inputs: &[Input], subscript: &Subscript, var: &str) -> bool {
    match subscript {
        Subscript::Var(name) => name.as_ref() == var,
        Subscript::Through(field) => inputs
            .iter()
            .filter(|input| input.name == field.input)
            .any(|input| input.at.values().any(|at| uses(inputs, at, var))),
    }
}

/// A value for an output, with no weight.
pub fn term(args: impl Into<Vec<Expr>>) -> Body<Expr> {
    Body::Term(Term::of(args.into()))
}

pub fn weighted(args: impl Into<Vec<Expr>>, weight: Expr) -> Body<Expr> {
    Body::Term(Term {
        args: args.into(),
        weight: Some(weight),
        measure: None,
    })
}

/// A dense stored dataset of a few rows and columns, and two tables, with their values.
#[derive(Clone, Debug)]
pub struct Dataset {
    pub rows: Frame,
    pub cols: Frame,
    pub entries: Frame,
    /// Another dataset, with a key that some of the strings of this one are in.
    pub table: Frame,
    /// And one with the first field of the row key as its key, or with two fields that are like it.
    pub sites: Frame,
    /// The calls and the reference blocks, if there are some.
    variants: Vec<Frame>,
    /// Intervals of the genome that do not overlap, if there are some.
    intervals: Option<Frame>,
    /// Frames over a dimension that is ragged in the rows, if there are some.
    pub(super) ragged: Vec<Frame>,
    data: BTreeMap<Name, ModelFrame>,
}

impl Dataset {
    /// The number of rows, or of columns.
    pub fn extent(&self, role: &str) -> usize {
        self.data["E"].extents[role]
    }

    /// Every stored frame, as [`Action::parse`] asks for them.
    pub fn stored(&self) -> Vec<Frame> {
        let frames = [
            &self.rows,
            &self.cols,
            &self.entries,
            &self.table,
            &self.sites,
        ];
        let frames = frames
            .into_iter()
            .chain(&self.variants)
            .chain(&self.intervals)
            .chain(&self.ragged);
        frames.cloned().collect()
    }

    /// The same, as [`ScheduledAction::parse`] asks for them.
    pub fn stored_frames(&self) -> Vec<StoredFrame> {
        let frames = self.stored().into_iter();
        frames.map(|frame| stored_frame(self, &frame)).collect()
    }

    /// The values of a stored frame, as [`eval`](crate::model::eval) asks for them.
    pub fn read(&self, _: &SourceId, frame: &Name) -> ModelFrame {
        self.data[frame].clone()
    }
}

impl Metadata for Dataset {
    fn coordinates(&self, dimension: &Dimension) -> usize {
        let frames = [("E", &self.entries), ("T", &self.table), ("S", &self.sites)];
        let intervals = self.intervals.iter().map(|frame| ("X", frame));
        let mut roles = frames
            .into_iter()
            .chain(intervals)
            .flat_map(|(name, frame)| {
                let roles = frame.roles().iter();
                roles.map(move |(role, dimension)| (name, role, dimension))
            });
        let role = roles.find(|(.., other)| *other == dimension);
        let (frame, role, _) = role.expect("a dimension of the dataset");
        self.data[frame].extents[role]
    }

    fn is_in_lists(&self, dimension: &Dimension) -> bool {
        self.entries.roles()["col"] == *dimension
    }

    fn listing(&self, dimension: &Dimension) -> Frame {
        let frames = [&self.rows, &self.cols, &self.table, &self.sites].into_iter();
        let mut frames = frames.chain(&self.intervals);
        let frame = frames.find(|frame| frame.roles().values().eq([dimension]));
        frame.expect("a dimension of the dataset").clone()
    }

    fn bytes(&self, frame: &Frame, field: &Name) -> u64 {
        let FrameKind::Read { name, .. } = frame.kind() else {
            panic!("only a stored frame has a size")
        };
        let ModelField::Values(values) = &self.data[name].fields[field] else {
            panic!("{field} is an index field")
        };
        8 * values.len() as u64
    }

    /// As a VDS is stored, in three strips.
    fn strips(&self, frame: &Frame) -> Option<(Layout, usize)> {
        let FrameKind::Read { name, .. } = frame.kind() else {
            return None;
        };
        let (along, sparse) = match &**name {
            "R" => (("row", Coord::Flat), None),
            "V" => (("col", Coord::Position), Some(("row", Coord::Flat))),
            "B" => (("col", Coord::Position), Some(("genome", Coord::Run))),
            _ => return None,
        };
        let sparse = sparse.map(|(role, coord)| (role.into(), Level::Sparse(coord)));
        let is_sparse = sparse.is_some();
        let fields = frame.fields().map(|(name, ty)| {
            let FieldType::Value(value) = ty else {
                panic!("{name} is an index field")
            };
            let is_flag = [PRESENT, COVERED].contains(&&**name);
            StoredField {
                name: name.clone(),
                value: value.clone(),
                nested: sparse.iter().cloned().collect(),
                fill: match is_flag {
                    _ if !is_sparse => None,
                    true => Some(Value::Bool(false)),
                    false => Some(Value::NA),
                },
                stored: if is_flag {
                    Stored::Constant(Value::Bool(true))
                } else {
                    Stored::Column
                },
            }
        });
        let layout = Layout {
            top: vec![("strip".into(), Coord::Position), (along.0.into(), along.1)],
            rows: if is_sparse { Rows::Some } else { Rows::Every },
            fields: fields.collect(),
        };
        Some((layout, 3))
    }

    /// Two rows are a file.
    fn files(&self, dimension: &Dimension) -> Vec<[Vec<Value>; 2]> {
        let frames = [("R", &self.rows), ("T", &self.table), ("S", &self.sites)];
        let mut frames = frames.into_iter();
        let frame = frames.find(|(_, frame)| frame.roles()["row"] == *dimension);
        let (name, frame) = frame.expect("a dimension that has a key");
        let data = &self.data[name];
        let keys = (0..data.extents["row"]).map(|row| {
            let key = frame
                .key_names()
                .iter()
                .map(|name| match &data.fields[name] {
                    ModelField::Values(values) => values[row].clone(),
                    ModelField::Index(_) => panic!("{name} is an index field"),
                });
            key.collect()
        });
        let keys: Vec<Vec<Value>> = keys.collect();
        let ends = |file: &[Vec<Value>]| [file[0].clone(), file[file.len() - 1].clone()];
        keys.chunks(2).map(ends).collect()
    }
}

/// A dataset with up to 5 rows and 5 columns, either of which may be 0. Every float is a small
/// multiple of 1/4, so sums are exact.
pub fn dataset(choices: &mut Choices) -> Dataset {
    let source = SourceId {
        path: "mt".into(),
        version: "1".into(),
    };
    let col_kind = DimensionKind::Discrete {
        key: Key::None,
        ties: false,
    };
    let (rows, cols) = (choices.below(6), choices.below(6));
    let (row_kind, row_keys) = row_keys(choices, rows);
    let row = Dimension::read(&source, "row", row_kind);
    let col = Dimension::read(&source, "col", col_kind);

    let mut data = BTreeMap::new();
    let mut frame = |name: &str, roles: Vec<(&str, &Dimension, usize)>, fields: Vec<(&str, _)>| {
        let extents: BTreeMap<Name, usize> = roles
            .iter()
            .map(|(role, _, extent)| ((*role).into(), *extent))
            .collect();
        let cells: usize = extents.values().product();
        let values = fields
            .iter()
            .map(|(field, ty)| {
                let mut value = |cell: usize| match (*field, &row_keys[..]) {
                    ("rid", keys) => keys[cell][0].clone(),
                    ("gene", [first, ..]) if first.len() > 1 => row_keys[cell][1].clone(),
                    _ => values::exact_value(choices, ty),
                };
                let field_values = (0..cells).map(&mut value).collect();
                ((*field).into(), ModelField::Values(field_values))
            })
            .collect();
        let fields = fields
            .into_iter()
            .map(|(field, ty)| (field.into(), ty))
            .collect();
        let roles = roles
            .into_iter()
            .map(|(role, dimension, _)| (role.into(), dimension.clone()))
            .collect();
        let values = ModelFrame {
            ragged: vec![],
            extents,
            fields: values,
        };
        data.insert(name.into(), values);
        Frame::read(&source, name, roles, fields).expect("the fields have different names")
    };
    let rows_frame = frame(
        "R",
        vec![("row", &row, rows)],
        vec![
            ("rid", HailType::Int32),
            ("AF", HailType::Float64),
            ("gene", HailType::Str),
        ],
    );
    let cols_frame = frame(
        "C",
        vec![("col", &col, cols)],
        vec![
            ("s", HailType::Str),
            ("pop", HailType::Str),
            ("is_case", HailType::Bool),
            ("w", HailType::Float64),
        ],
    );
    let entries = frame(
        "E",
        vec![("row", &row, rows), ("col", &col, cols)],
        vec![
            ("GT", HailType::Call),
            ("DP", HailType::Int32),
            ("y", HailType::Float64),
        ],
    );
    let table = table(choices, &mut data);
    let sites = sites(choices, &mut data);
    Dataset {
        rows: rows_frame,
        cols: cols_frame,
        entries,
        table,
        sites,
        variants: vec![],
        intervals: None,
        ragged: vec![],
        data,
    }
}

/// The contig that generated reference data is along. Some rows are outside it, or have no locus.
pub(super) fn contig() -> Domain {
    Domain {
        contig: "chr1".into(),
        length: 6,
    }
}

impl Dataset {
    /// The frame `X`, if there is one.
    pub fn intervals(&self) -> Option<&Frame> {
        self.intervals.as_ref()
    }

    /// Intervals of the contig that do not overlap, called `X`. Some have no point, and one can have no ends.
    pub fn with_intervals(mut self, choices: &mut Choices) -> (Dataset, Frame) {
        let source = SourceId {
            path: "exons".into(),
            version: "1".into(),
        };
        let (mut keys, mut at) = (vec![], 1);
        while at <= contig().length && !choices.one_in(5) {
            let mut upto = |bound| i32::try_from(choices.below(bound)).expect("small");
            let start = at + upto(2);
            let end = (start + upto(4)).min(contig().length + 1);
            if keys.last() != Some(&[Value::Int32(start), Value::Int32(end)]) && start <= end {
                keys.push([Value::Int32(start), Value::Int32(end)]);
            }
            at = end.max(at + 1);
        }
        if choices.one_in(4) {
            keys.push([Value::NA, Value::NA]);
        }
        let of_key = |i: usize| ModelField::Values(keys.iter().map(|key| key[i].clone()).collect());
        let kind = DimensionKind::Discrete {
            key: Key::Fields(vec!["start".into(), "end".into()]),
            ties: false,
        };
        let names = keys
            .iter()
            .map(|_| values::exact_value(choices, &HailType::Str));
        let fields = [
            ("start".into(), of_key(0)),
            ("end".into(), of_key(1)),
            ("name".into(), ModelField::Values(names.collect())),
        ];
        let data = ModelFrame {
            ragged: vec![],
            extents: [("exon".into(), keys.len())].into(),
            fields: fields.into(),
        };
        self.data.insert("X".into(), data);
        let roles = [("exon".into(), Dimension::read(&source, "exon", kind))];
        let types = [
            ("start", HailType::Int32),
            ("end", HailType::Int32),
            ("name", HailType::Str),
        ];
        let types = types.map(|(name, ty)| (name.into(), ty));
        let frame = Frame::read(&source, "X", roles.into(), types.into());
        let frame = frame.expect("the fields have different names");
        self.intervals = Some(frame.clone());
        (self, frame)
    }

    /// Two frames over the alleles of each row, up to 3 of them: `A` has the row's, and `D` a value for each
    /// column too, if there is a column. And calls of them for each entry, called `G`: `GT` holds the alleles,
    /// and `num` has numbers that count them, and does not say so.
    #[must_use]
    pub fn with_ragged(mut self, choices: &mut Choices) -> Dataset {
        let source = SourceId {
            path: "mt".into(),
            version: "1".into(),
        };
        let [row, col] = ["row", "col"].map(|role| dimension(&self.entries, role));
        let (rows, cols) = (self.extent("row"), self.extent("col"));
        let kind = DimensionKind::Discrete {
            key: Key::Range,
            ties: false,
        };
        let parents = [("row".into(), row.clone())];
        let allele = Dimension::read_under(&source, "allele", kind, parents.into());
        let allele = allele.expect("the row is there");
        let counts: Vec<usize> = (0..rows).map(|_| choices.below(4)).collect();
        let starts = |counts: &mut dyn Iterator<Item = usize>| {
            let mut starts = vec![0];
            counts.for_each(|count| starts.push(starts[starts.len() - 1] + count));
            starts
        };
        let a = (
            "A",
            vec![("row", row.clone(), rows)],
            starts(&mut counts.iter().copied()),
            vec![("AC", HailType::Int32), ("name", HailType::Str)],
        );
        // The rows vary fastest among the entries, whose roles are in the order of their names.
        let d = (
            "D",
            vec![("row", row, rows), ("col", col, cols)],
            starts(&mut (0..cols).flat_map(|_| counts.iter().copied())),
            vec![("AD", HailType::Float64)],
        );
        let count = if cols == 0 { 1 } else { 2 };
        for (name, flat, starts, fields) in [a, d].into_iter().take(count) {
            let cells = starts[starts.len() - 1];
            let values = fields.iter().map(|(field, ty)| {
                let values = (0..cells).map(|_| values::exact_value(choices, ty));
                (Name::from(*field), ModelField::Values(values.collect()))
            });
            let data = ModelFrame {
                extents: (flat
                    .iter()
                    .map(|(role, _, extent)| (Name::from(*role), *extent)))
                .collect(),
                ragged: vec![("allele".into(), starts)],
                fields: values.collect(),
            };
            self.data.insert(name.into(), data);
            let roles = flat.into_iter().map(|(role, over, _)| (role.into(), over));
            let roles = roles.chain([("allele".into(), allele.clone())]).collect();
            let fields = fields.into_iter().map(|(field, ty)| (field.into(), ty));
            let frame = Frame::read(&source, name, roles, fields.collect());
            self.ragged
                .push(frame.expect("the row is one of its roles"));
        }

        let mut calls = || {
            let cells = (0..cols).flat_map(|_| counts.iter());
            let cells = cells.map(|count| match (choices.below(6), *count) {
                (5, _) => Value::NA,
                (ploidy, count) => {
                    let ploidy = if count == 0 { 0 } else { 2 - ploidy / 3 };
                    let numbers = (0..ploidy).map(|_| choices.below(count));
                    let numbers = numbers.map(|number| u32::try_from(number).expect("small"));
                    let call = call::pack(&numbers.collect::<Vec<_>>(), choices.one_in(3));
                    Value::Call(call.expect("they are small"))
                }
            });
            ModelField::Values(cells.collect())
        };
        let data = ModelFrame {
            extents: [("row".into(), rows), ("col".into(), cols)].into(),
            ragged: vec![],
            fields: [("GT".into(), calls()), ("num".into(), calls())].into(),
        };
        self.data.insert("G".into(), data);
        let roles = self.entries.roles().clone();
        let types = ["GT", "num"].map(|field| (field.into(), HailType::Call));
        let holds = vec![("GT".into(), self.ragged[0].clone())];
        let frame = Frame::read_calls(&source, "G", roles, types.into(), holds);
        self.ragged.push(frame.expect("only the alleles are new"));
        self
    }

    /// Calls at some of the entries, called `V`, and blocks of reference data for each column, called
    /// `B`. The first field of the row key is the locus.
    pub fn with_variants(mut self, choices: &mut Choices) -> (Dataset, Frame, Frame) {
        // The rows are stored with them, in the same strips.
        let source = SourceId {
            path: "mt".into(),
            version: "1".into(),
        };
        let genome = Dimension::continuous("genome", contig());
        let length = usize::try_from(contig().length).expect("small");
        let (rows, cols) = (self.extent("row"), self.extent("col"));
        let mut stored = |name: &str,
                          roles: [(&str, &Dimension, usize); 2],
                          fields: Vec<(&str, HailType, Vec<Value>)>| {
            let of_roles = roles.map(|(role, over, _)| (role.into(), over.clone()));
            let types = fields.iter();
            let types = types.map(|(field, ty, _)| ((*field).into(), ty.clone()));
            let frame = Frame::read(&source, name, of_roles.into(), types.collect());
            let values = fields.into_iter();
            let values = values.map(|(name, _, values)| (name.into(), ModelField::Values(values)));
            let data = ModelFrame {
                ragged: vec![],
                extents: roles.map(|(role, _, extent)| (role.into(), extent)).into(),
                fields: values.collect(),
            };
            self.data.insert(name.into(), data);
            frame.expect("the fields have different names")
        };

        let is_present: Vec<bool> = (0..rows * cols).map(|_| choices.one_in(3)).collect();
        let mut called = |ty: HailType| {
            let cells = is_present.iter();
            let values = cells.map(|is_present| match is_present {
                true => values::exact_value(choices, &ty),
                false => Value::NA,
            });
            let values = values.collect();
            (ty, values)
        };
        let [gt, dp, y] = [HailType::Call, HailType::Int32, HailType::Float64].map(&mut called);
        let present = is_present.iter().map(|x| Value::Bool(*x)).collect();
        let [row, col] = ["row", "col"].map(|role| dimension(&self.entries, role));
        let calls = stored(
            "V",
            [("row", &row, rows), ("col", &col, cols)],
            vec![
                ("GT", gt.0, gt.1),
                ("DP", dp.0, dp.1),
                ("y", y.0, y.1),
                (PRESENT, HailType::Bool, present),
            ],
        );

        // The roles of a model frame are in the order of their names, so the genome is the last.
        let (mut covered, mut depths, mut least) = (vec![], vec![], vec![]);
        for _ in 0..cols {
            let mut left = 0;
            let mut block = None;
            for _ in 0..length {
                if left == 0 {
                    left = 1 + choices.below(4);
                    block = (!choices.one_in(3))
                        .then(|| [0; 2].map(|_| values::exact_value(choices, &HailType::Int32)));
                }
                left -= 1;
                covered.push(Value::Bool(block.is_some()));
                let [depth, min] = block.clone().unwrap_or([Value::NA, Value::NA]);
                depths.push(depth);
                least.push(min);
            }
        }
        let reference = stored(
            "B",
            [("genome", &genome, length), ("col", &col, cols)],
            vec![
                ("MIN_DP", HailType::Int32, least),
                ("DP", HailType::Int32, depths),
                (COVERED, HailType::Bool, covered),
            ],
        );
        self.variants = vec![calls.clone(), reference.clone()];
        (self, calls, reference)
    }

    /// Alleles for each row, and calls that count them among those that the entry has, as Hail 2 stores them: `LGT`
    /// is a call of places in `LA`, which is a list of places in `alleles`. Some of the calls and lists are not
    /// valid, which Hail 2 calls an error and we `NA`. It follows [`with_variants`](Dataset::with_variants), and
    /// gives the new `V`.
    ///
    /// # Panics
    ///
    /// If there are no calls.
    pub fn with_alleles(mut self, choices: &mut Choices) -> (Dataset, Frame) {
        const ALLELES: [&str; 7] = ["A", "C", "G", "T", "AT", "*", "<DEL>"];
        let rows = self.extent("row");
        let mut counts = Vec::new();
        let alleles = (0..rows).map(|_| {
            let count = 1 + choices.below(4);
            let is_known = !choices.one_in(6);
            counts.push(if is_known { count } else { 0 });
            let mut allele = |i: usize| {
                Value::Str((*choices.pick(&ALLELES[..if i == 0 { 5 } else { 7 }])).into())
            };
            let alleles = (0..count).map(&mut allele).collect();
            if is_known {
                Value::Array(alleles)
            } else {
                Value::NA
            }
        });
        let alleles: Vec<Value> = alleles.collect();
        self.rows = self.with_field(
            "R",
            &self.rows.clone(),
            "alleles",
            HailType::array(HailType::Str),
            alleles,
        );

        let calls = self.variants[0].clone();
        let ModelField::Values(present) = self.data["V"].fields[PRESENT].clone() else {
            unreachable!("it is a value")
        };
        let cols = self.extent("col");
        let mut local = |cell: usize| -> [Value; 2] {
            if present[cell] != Value::Bool(true) {
                return [Value::NA, Value::NA];
            }
            // The columns are the first role, by name.
            let count = counts[cell % rows];
            let own = (1..count).filter(|_| choices.one_in(2));
            let own: Vec<Value> = [0]
                .into_iter()
                .chain(own)
                .map(|i| Value::Int32(i32::try_from(i).expect("small")))
                .collect();
            // One in eight has an allele that there may not be.
            let known = own.len() + usize::from(choices.one_in(8));
            let mut allele = || u32::try_from(choices.below(known)).expect("small");
            let call = call::pack(&[allele(), allele()], false).expect("they are small");
            let call = if choices.one_in(8) {
                Value::NA
            } else {
                Value::Call(call)
            };
            [
                call,
                if choices.one_in(8) {
                    Value::NA
                } else {
                    Value::Array(own)
                },
            ]
        };
        let (calls_of, lists) = (0..rows * cols)
            .map(&mut local)
            .map(|[call, list]| (call, list))
            .unzip();
        let calls = self.with_field("V", &calls, "LGT", HailType::Call, calls_of);
        let calls = self.with_field("V", &calls, "LA", HailType::array(HailType::Int32), lists);
        self.variants[0] = calls.clone();
        (self, calls)
    }

    /// The stored frame with one more field, before the others.
    fn with_field(
        &mut self,
        stored: &str,
        frame: &Frame,
        name: &str,
        ty: HailType,
        values: Vec<Value>,
    ) -> Frame {
        let FrameKind::Read { source, .. } = frame.kind() else {
            panic!("only a stored frame has more fields")
        };
        let fields = frame.fields().map(|(name, ty)| match ty {
            FieldType::Value(ty) => (name.clone(), ty.clone()),
            FieldType::Index(_) => panic!("{name} is an index field"),
        });
        let fields = [(name.into(), ty)].into_iter().chain(fields).collect();
        let data = self.data.get_mut(stored).expect("it is stored");
        data.fields.insert(name.into(), ModelField::Values(values));
        let frame = Frame::read(source, stored, frame.roles().clone(), fields);
        frame.expect("the name is new")
    }
}

/// The key of some rows, in order: their numbers, or numbers with gaps and perhaps an `NA`, or two
/// fields that can repeat.
fn row_keys(choices: &mut Choices, rows: usize) -> (DimensionKind, Vec<Vec<Value>>) {
    let shape = choices.below(4);
    let mut last = -1;
    let mut number = |step: usize| {
        last += i32::try_from(step).expect("small");
        Value::Int32(last)
    };
    let mut keys: Vec<Vec<Value>> = match shape {
        0 | 1 => (0..rows).map(|_| vec![number(1)]).collect(),
        2 => (0..rows)
            .map(|_| vec![number(1 + choices.below(2))])
            .collect(),
        _ => (0..rows).map(|_| two_fields(choices)).collect(),
    };
    if shape == 2 && choices.below(2) == 1 && rows > 0 {
        keys[rows - 1] = vec![Value::NA];
    }
    keys.sort_by(|a, b| key_order(a, b));
    let fields = ["rid".into(), "gene".into()];
    let kind = DimensionKind::Discrete {
        key: Key::Fields(fields[..if shape == 3 { 2 } else { 1 }].to_vec()),
        ties: keys.windows(2).any(|pair| pair[0] == pair[1]),
    };
    (kind, keys)
}

fn two_fields(choices: &mut Choices) -> Vec<Value> {
    let number = match choices.below(6) {
        5 => Value::NA,
        number => Value::Int32(i32::try_from(number).expect("small")),
    };
    vec![number, values::exact_value(choices, &HailType::Str)]
}

/// A table of up to 7 rows, whose key is `pos`, or `pos` and `alt`. Either can be `NA`.
fn sites(choices: &mut Choices, data: &mut BTreeMap<Name, ModelFrame>) -> Frame {
    let source = SourceId {
        path: "sites".into(),
        version: "1".into(),
    };
    let length = 1 + choices.below(2);
    let count = choices.below(8);
    let mut keys: Vec<Vec<Value>> = (0..count).map(|_| two_fields(choices)).collect();
    keys.sort_by(|a, b| key_order(a, b));
    keys.dedup_by(|a, b| a[..length] == b[..length]);
    let of_key = |i: usize| ModelField::Values(keys.iter().map(|key| key[i].clone()).collect());
    let depths = keys
        .iter()
        .map(|_| values::exact_value(choices, &HailType::Float64));
    let depths = ModelField::Values(depths.collect());
    let values = ModelFrame {
        ragged: vec![],
        extents: [("row".into(), keys.len())].into(),
        fields: [
            ("pos".into(), of_key(0)),
            ("alt".into(), of_key(1)),
            ("depth".into(), depths),
        ]
        .into(),
    };
    data.insert("S".into(), values);
    let fields = [
        ("pos".into(), HailType::Int32),
        ("alt".into(), HailType::Str),
        ("depth".into(), HailType::Float64),
    ];
    let key = fields[..length].iter().map(|(name, _)| Name::clone(name));
    let kind = DimensionKind::Discrete {
        key: Key::Fields(key.collect()),
        ties: false,
    };
    let roles = [("row".into(), Dimension::read(&source, "row", kind))];
    Frame::read(&source, "S", roles.into(), fields.into()).expect("the fields have different names")
}

/// A table with a string as its key, which can be `NA`, and up to 5 rows.
fn table(choices: &mut Choices, data: &mut BTreeMap<Name, ModelFrame>) -> Frame {
    let source = SourceId {
        path: "ht".into(),
        version: "1".into(),
    };
    let kind = DimensionKind::Discrete {
        key: Key::Fields(vec!["name".into()]),
        ties: false,
    };
    // In the order of the key.
    let keys = ["", "EUR", "a", "b"].map(|key| Value::Str(key.into()));
    let keys = keys.into_iter().chain([Value::NA]);
    let keys: Vec<Value> = keys.filter(|_| choices.below(3) > 0).collect();
    let mut values = |ty: HailType| {
        let values = keys.iter().map(|_| values::exact_value(choices, &ty));
        ModelField::Values(values.collect())
    };
    let fields = [
        ("score".into(), values(HailType::Float64)),
        ("size".into(), values(HailType::Int32)),
        ("name".into(), ModelField::Values(keys.clone())),
    ];
    let values = ModelFrame {
        ragged: vec![],
        extents: [("row".into(), keys.len())].into(),
        fields: fields.into(),
    };
    data.insert("T".into(), values);
    let roles = [("row".into(), Dimension::read(&source, "row", kind))];
    let fields = vec![
        ("name".into(), HailType::Str),
        ("score".into(), HailType::Float64),
        ("size".into(), HailType::Int32),
    ];
    Frame::read(&source, "T", roles.into(), fields).expect("the fields have different names")
}

/// A program of up to eight frames over a dataset, which ends in one of them. Expressions do not raise.
/// It can look up in the dataset's table and in its own frames, and group them.
pub fn action(choices: &mut Choices, dataset: &Dataset) -> Action {
    let mut frames = vec![
        dataset.entries.clone(),
        dataset.rows.clone(),
        dataset.cols.clone(),
        dataset.table.clone(),
        dataset.sites.clone(),
    ];
    for _ in 0..=choices.below(8) {
        if choices.one_in(3) {
            let next = if choices.below(2) == 1 {
                grouped(choices, &frames)
            } else {
                looked_up(choices, &frames)
            };
            frames.extend(next);
            continue;
        }
        let next = match choices.below(3) {
            1 => made(choices, &frames),
            _ => computed(choices, &frames),
        };
        frames.push(next);
    }
    if choices.one_in(3) {
        frames.extend(together(choices, &frames, computed));
    }
    // Mostly the last, which depends on the most.
    let last = frames.len() - 1;
    let chosen = if choices.one_in(4) {
        choices.below(frames.len())
    } else {
        last
    };
    let chosen = &frames[chosen];
    let returned = if choices.one_in(4) {
        None
    } else {
        without_index_fields(chosen)
    };
    Action::Collect(returned.unwrap_or_else(|| chosen.clone()))
}

/// The values of a frame that also has index fields, which an engine does not return.
fn without_index_fields(frame: &Frame) -> Option<Frame> {
    let values = value_fields("F", frame);
    if values.is_empty() || values.len() == frame.fields().count() {
        return None;
    }
    let roles = frame.roles().iter();
    let at: BTreeMap<_, _> = roles
        .map(|(role, _)| (role.clone(), Subscript::Var(role.clone())))
        .collect();
    let vars = frame.roles().iter();
    let over = Loop {
        vars: vars
            .map(|(role, over)| (role.clone(), over.clone()))
            .collect(),
        inputs: vec![Input {
            name: "F".into(),
            frame: frame.clone(),
            at: at.clone(),
        }],
        clauses: vec![],
        to: at,
    };
    let outputs = values.into_iter();
    let outputs = outputs.map(|(f, _)| (f.field.clone(), None, term([Expr::Field(f)])));
    let copied = Statement::over(over, outputs.collect());
    Some(Frame::index(copied).expect("a copy of some fields"))
}

/// Small expressions that do not raise.
pub const SHAPE: Shape = Shape {
    depth: 2,
    may_raise: false,
};

/// The fields of a frame that any expression can read, under the name of an input. One that holds coordinates
/// cannot be in a struct, or next to a call that does not.
pub fn value_fields(input: &str, frame: &Frame) -> Vec<(FieldRef, HailType)> {
    frame
        .fields()
        .filter_map(|(name, ty)| match ty {
            FieldType::Value(ty) if frame.held(name).is_none() => {
                Some((FieldRef::new(input, name), ty.clone()))
            }
            _ => None,
        })
        .collect()
}

/// Up to two fields that a frame can be sorted by.
pub(super) fn sort_key(choices: &mut Choices, fields: &[(Name, HailType)]) -> Vec<Name> {
    let sortable = fields.iter().filter(|(_, ty)| ty.is_sortable());
    let mut names: Vec<Name> = sortable.map(|(name, _)| name.clone()).collect();
    let mut key = Vec::new();
    for _ in 0..choices.below(3).min(names.len()) {
        key.push(names.remove(choices.below(names.len())));
    }
    key
}

/// A filter, or less often a sort.
pub(super) fn made(choices: &mut Choices, frames: &[Frame]) -> Frame {
    let candidates: Vec<&Frame> = frames.iter().filter(|f| f.roles().len() == 1).collect();
    let frame = *recent(choices, &candidates);
    let fields = value_fields(THIS, frame);
    if choices.one_in(4) {
        let fields = fields.into_iter().map(|(field, ty)| (field.field, ty));
        let by = sort_key(choices, &fields.collect::<Vec<_>>());
        let index = format!("up{}", frame.fields().count());
        return frame.sort(&by, &index).expect("fields that can be sorted");
    }
    let keep = exprs::expr(choices, &fields, &HailType::Bool, SHAPE);
    // Filtering a filtered frame needs a second name.
    let index = format!("up{}", frame.fields().count());
    frame.filter(&keep, &index).expect("a well-typed filter")
}

/// The names and types of the fields that a key can have.
fn key_fields(frame: &Frame) -> Vec<(Name, HailType)> {
    let fields = value_fields(THIS, frame).into_iter();
    let fields = fields.filter(|(_, ty)| ty.is_sortable());
    fields.map(|(field, ty)| (field.field, ty)).collect()
}

/// The groups of a frame, and the frame with an index field into them.
pub(super) fn grouped(choices: &mut Choices, frames: &[Frame]) -> Vec<Frame> {
    let candidates: Vec<&Frame> = frames.iter().filter(|f| f.roles().len() == 1).collect();
    let frame = *recent(choices, &candidates);
    let by = sort_key(choices, &key_fields(frame));
    let index = format!("to{}", frame.fields().count());
    let (groups, members) = frame.group(&by, &index).expect("fields that can be a key");
    vec![groups, members]
}

/// A frame with an index field into one that has a key, and mostly one that reads through it. There is
/// none if nothing can be looked up.
fn looked_up(choices: &mut Choices, frames: &[Frame]) -> Vec<Frame> {
    let asking = |into: &Frame| -> Vec<Frame> {
        let key = into.unique_key().unwrap_or_default();
        let has = |frame: &&Frame| {
            let fields = key_fields(frame);
            let is_there = |(_, ty): &(Name, HailType)| fields.iter().any(|(_, other)| other == ty);
            frame.roles().len() == 1 && key.iter().all(is_there)
        };
        let frames = frames.iter().filter(|_| !key.is_empty());
        frames.filter(has).cloned().collect()
    };
    let pairs = frames.iter().flat_map(|into| {
        let asking = asking(into).into_iter();
        asking.map(move |frame| (frame, into))
    });
    let pairs: Vec<(Frame, &Frame)> = pairs.collect();
    if pairs.is_empty() {
        return vec![];
    }
    let (frame, into) = recent(choices, &pairs);
    let key = into.unique_key().expect("it was found above");
    let fields = key_fields(frame);
    let at = key.iter().map(|(_, ty)| {
        let same: Vec<&(Name, HailType)> = fields.iter().filter(|(_, other)| other == ty).collect();
        choices.pick(&same).0.clone()
    });
    let at: Vec<Name> = at.collect();
    let index = format!("at{}", frame.fields().count());
    let asking = frame.lookup(&at, into, &index).expect("a well-typed key");
    if choices.one_in(4) {
        return vec![asking];
    }
    let read = found(choices, &asking, &index, into);
    vec![asking, read]
}

/// Values computed from a frame and from what its index field points to.
fn found(choices: &mut Choices, asking: &Frame, index: &str, into: &Frame) -> Frame {
    let (role, over) = asking.only_role().expect("a Lookup has one");
    let (key, _) = into.only_role().expect("a frame with a key has one");
    let here: BTreeMap<_, _> = [(role.clone(), Subscript::Var("a".into()))].into();
    let inputs = vec![
        Input {
            name: "A".into(),
            frame: asking.clone(),
            at: here.clone(),
        },
        Input {
            name: "I".into(),
            frame: into.clone(),
            at: [(key.clone(), through("A", index))].into(),
        },
    ];
    let there = value_fields("I", into);
    let both = [value_fields("A", asking), there.clone()].concat();
    let value = |choices: &mut Choices| {
        if choices.below(2) == 1 {
            return term([Expr::Field(choices.pick(&there).0.clone())]);
        }
        let ty = choices.pick(&there).1.clone();
        term([exprs::expr(choices, &both, &ty, SHAPE)])
    };
    let count = 1 + choices.below(2);
    let outputs = (0..count).map(|i| (format!("x{i}").into(), None, value(choices)));
    let outputs = outputs.collect();
    let over = Loop {
        vars: vec![("a".into(), over.clone())],
        inputs,
        clauses: vec![],
        to: here,
    };
    Frame::index(Statement::over(over, outputs)).expect("a well-typed statement")
}

/// The last one half of the time, so that programs build on what they have.
pub(super) fn recent<'a, T>(choices: &mut Choices, items: &'a [T]) -> &'a T {
    if choices.below(2) == 1 {
        &items[items.len() - 1]
    } else {
        choices.pick(items)
    }
}

/// The inputs and variables of a loop, as they are chosen.
#[derive(Default)]
struct Draft {
    vars: Vec<(Name, Dimension)>,
    inputs: Vec<Input>,
}

impl Draft {
    /// The variable over a dimension. There is one for each.
    fn var(&mut self, dimension: &Dimension) -> Name {
        if let Some((name, _)) = self.vars.iter().find(|(_, other)| other == dimension) {
            return name.clone();
        }
        let name = Name::from(format!("{}{}", dimension.label(), self.vars.len()));
        self.vars.push((name.clone(), dimension.clone()));
        name
    }

    fn input(&mut self, frame: &Frame, at: BTreeMap<Name, Subscript>) -> Name {
        let same = |input: &&Input| input.frame == *frame && input.at == at;
        if let Some(input) = self.inputs.iter().find(same) {
            return input.name.clone();
        }
        let name = Name::from(format!("i{}", self.inputs.len()));
        self.inputs.push(Input {
            name: name.clone(),
            frame: frame.clone(),
            at,
        });
        name
    }

    /// Add a frame, each of whose dimensions is read directly or through an index field.
    fn read(&mut self, choices: &mut Choices, frames: &[Frame], frame: &Frame) {
        let at = frame
            .roles()
            .iter()
            .map(|(role, dimension)| (role.clone(), self.subscript(choices, frames, dimension)))
            .collect();
        self.input(frame, at);
    }

    fn subscript(
        &mut self,
        choices: &mut Choices,
        frames: &[Frame],
        dimension: &Dimension,
    ) -> Subscript {
        let pointing: Vec<(&Frame, &Name)> = frames
            .iter()
            .flat_map(|frame| frame.fields().map(move |(name, ty)| (frame, name, ty)))
            .filter(|(_, _, ty)| matches!(ty, FieldType::Index(index) if index.into == *dimension))
            .map(|(frame, name, _)| (frame, name))
            .collect();
        if pointing.is_empty() || choices.below(3) == 0 {
            return Subscript::Var(self.var(dimension));
        }
        let (frame, field) = *choices.pick(&pointing);
        let at = frame
            .roles()
            .iter()
            .map(|(role, from)| (role.clone(), Subscript::Var(self.var(from))))
            .collect();
        let input = self.input(frame, at);
        Subscript::Through(FieldRef {
            input,
            field: field.clone(),
        })
    }
}

/// Whether a computed frame may have another field of this name.
fn is_generated(name: &Name) -> bool {
    name.starts_with('x') || **name == *"at"
}

fn computed(choices: &mut Choices, frames: &[Frame]) -> Frame {
    let mut draft = Draft::default();
    let main = recent(choices, frames);
    draft.read(choices, frames, main);
    if choices.below(2) == 1 {
        let other = choices.pick(frames);
        draft.read(choices, frames, other);
    }
    let fields: Vec<_> = draft
        .inputs
        .iter()
        .flat_map(|input| value_fields(&input.name, &input.frame))
        .collect();

    // Two variables over dimensions with one label need different roles.
    let mut to = BTreeMap::new();
    let mut clauses = Vec::new();
    let mut collides = false;
    for (name, dimension) in &draft.vars {
        if choices.below(3) == 1 {
            clauses.push((name.clone(), Clause::Reduce));
            continue;
        }
        let role = if to.contains_key(dimension.label()) {
            name.clone()
        } else {
            dimension.label().clone()
        };
        // An index field of a frame over this variable alone.
        let own = [Subscript::Var(name.clone())];
        let inputs = draft.inputs.iter();
        let pointing: Vec<(FieldRef, bool)> = inputs
            .filter(|input| input.at.values().eq(&own))
            .flat_map(|input| {
                let fields = input.frame.fields().filter_map(|(field, ty)| match ty {
                    FieldType::Index(ty) => Some((field, ty.one_to_one)),
                    FieldType::Value(_) => None,
                });
                fields.map(|(field, one_to_one)| (FieldRef::new(&input.name, field), one_to_one))
            })
            .collect();
        let subscript = if !pointing.is_empty() && choices.one_in(3) {
            let (field, one_to_one) = choices.pick(&pointing).clone();
            collides |= !one_to_one;
            Subscript::Through(field)
        } else {
            Subscript::Var(name.clone())
        };
        to.insert(role, subscript);
    }

    let mut outputs: Vec<(Name, Option<Name>, Body<Expr>)> = Vec::new();
    // A key under its own name, so that the frame can be looked up in.
    let keys = draft.inputs.iter().flat_map(|input| {
        let names = input.frame.key_names().iter();
        let held = names.filter(|name| input.frame.field(name).is_some());
        held.map(|name| (name.clone(), FieldRef::new(&input.name, name)))
    });
    let keys: Vec<(Name, FieldRef)> = keys.filter(|(name, _)| !is_generated(name)).collect();
    if clauses.is_empty() && !collides && !keys.is_empty() && choices.one_in(2) {
        let (name, field) = choices.pick(&keys).clone();
        outputs.push((name, None, term([Expr::Field(field)])));
    }
    for i in 0..=choices.below(2) {
        let combines = !clauses.is_empty() || collides || choices.one_in(5);
        let numbers = [HailType::Int32, HailType::Float64, HailType::Int64];
        let arg = |choices: &mut Choices, ty: &HailType| exprs::expr(choices, &fields, ty, SHAPE);
        let (aggregator, args) = if !combines {
            let ty = if fields.is_empty() || choices.below(2) == 0 {
                values::hail_type(choices, 0)
            } else {
                choices.pick(&fields).1.clone()
            };
            (None, vec![arg(choices, &ty)])
        } else if (!clauses.is_empty() || collides) && choices.below(3) == 0 {
            (Some(Name::from("count")), vec![])
        } else {
            let name = *choices.pick(&["sum", "mean"]);
            let ty = choices.pick(&numbers).clone();
            (Some(Name::from(name)), vec![arg(choices, &ty)])
        };
        let weight = (combines && choices.below(2) == 1).then(|| arg(choices, &HailType::Bool));
        let value = Body::Term(Term {
            weight,
            ..Term::of(args)
        });
        outputs.push((Name::from(format!("x{i}")), aggregator, value));
    }
    // An index field of an input, or a variable's own coordinates.
    if clauses.is_empty() && !collides && choices.one_in(3) {
        let own = draft
            .vars
            .iter()
            .map(|(name, _)| Subscript::Var(name.clone()));
        let held = draft.inputs.iter().flat_map(|input| {
            let indices = input
                .frame
                .fields()
                .filter(|(_, ty)| matches!(ty, FieldType::Index(_)));
            indices.map(|(field, _)| through(&input.name, field))
        });
        let subscripts: Vec<Subscript> = own.chain(held).collect();
        if !subscripts.is_empty() {
            let at = Body::Index(choices.pick(&subscripts).clone());
            outputs.push(("at".into(), None, at));
        }
    }
    let over = Loop {
        vars: draft.vars,
        inputs: draft.inputs,
        clauses,
        to,
    };
    Frame::index(Statement::over(over, outputs)).expect("a well-typed statement")
}

/// The lines of two frames over the same dimensions in one statement, if `next` or what there is gives such. Mostly
/// each has its own loop. Some two sums write one field.
pub(super) fn together(
    choices: &mut Choices,
    frames: &[Frame],
    next: fn(&mut Choices, &[Frame]) -> Frame,
) -> Option<Frame> {
    let more: Vec<Frame> = (0..8).map(|_| next(choices, frames)).collect();
    let computed = frames
        .iter()
        .chain(&more)
        .filter_map(|frame| match frame.kind() {
            FrameKind::Index(statement) if statement.bare.is_none() => Some((frame, statement)),
            _ => None,
        });
    let computed: Vec<(&Frame, &Statement)> = computed.collect();
    let pairs = computed.iter().enumerate().flat_map(|(i, (frame, one))| {
        let others = computed[i + 1..].iter();
        let same = others.filter(|(other, _)| frame.header() == other.header());
        same.map(move |(_, other)| [*one, *other])
    });
    let pairs: Vec<[&Statement; 2]> = pairs.collect();
    if pairs.is_empty() {
        return None;
    }
    let [one, other] = *choices.pick(&pairs);
    let mut outputs: Vec<Output<Expr>> = Vec::new();
    for output in one.outputs.iter().chain(&other.outputs) {
        let lines = output.lines.iter().map(|line| Line {
            over: line.over.clone(),
            value: untyped(&line.value),
        });
        let mut lines: Vec<Line<Expr>> = lines.collect();
        let is_sum = |by: &Option<Name>| by.as_deref() == Some("sum");
        if let Some(last) = outputs.last_mut()
            && is_sum(&last.aggregator)
            && is_sum(&output.aggregator)
            && choices.below(2) == 1
        {
            let one = last.clone();
            last.lines.append(&mut lines);
            let both = Statement {
                outputs: vec![last.clone()],
                bare: None,
            };
            // Unless one is of integers, and the other is not.
            if Frame::index(both).is_ok() {
                continue;
            }
            lines = last.lines.split_off(one.lines.len());
        }
        let is_known = outputs.iter().any(|known| known.name == output.name);
        let name = if is_known || is_generated(&output.name) {
            format!("x{}", outputs.len()).into()
        } else {
            output.name.clone()
        };
        let aggregator = output.aggregator.clone();
        outputs.push(Output {
            name,
            aggregator,
            lines,
        });
    }
    let both = Statement {
        outputs,
        bare: None,
    };
    Some(Frame::index(both).expect("each is well-typed"))
}

/// What a line gives its field, as it was before it was checked.
pub fn untyped(value: &Body) -> Body<Expr> {
    let written = |expr: &TypedExpr| expr.rename(&FieldRef::clone);
    match value {
        Body::Term(term) => Body::Term(Term {
            args: term.args.iter().map(written).collect(),
            weight: term.weight.as_ref().map(written),
            measure: term.measure.clone(),
        }),
        Body::Index(at) => Body::Index(at.clone()),
    }
}

/// The action that is read from what this one prints, if it prints the same, also with short arrows.
///
/// # Errors
///
/// If it does not, or if what is printed cannot be read.
pub fn read_back(action: &Action, stored: &[Frame]) -> Result<Action, String> {
    let texts = [action.to_string(), format!("{action:#}")];
    let mut read = Vec::new();
    for text in &texts {
        let action = Action::parse(text, stored).map_err(|error| format!("{error}\n{text}"))?;
        let again = [action.to_string(), format!("{action:#}")];
        if again != texts {
            return Err(format!("{text}\nprints as\n{}{}", again[0], again[1]));
        }
        read.push(action);
    }
    Ok(read.remove(0))
}

/// The scheduled action that is read from what this one prints, if it prints the same, as
/// [`read_back`] has it.
///
/// # Errors
///
/// If it does not, or if what is printed cannot be read.
pub fn read_back_scheduled(
    action: &ScheduledAction,
    stored: &[StoredFrame],
) -> Result<ScheduledAction, String> {
    let texts = [action.to_string(), format!("{action:#}")];
    let mut read = Vec::new();
    for text in &texts {
        let action = ScheduledAction::parse(text, stored);
        let action = action.map_err(|error| format!("{error}\n{text}"))?;
        let again = [action.to_string(), format!("{action:#}")];
        if again != texts {
            return Err(format!("{text}\nprints as\n{}{}", again[0], again[1]));
        }
        read.push(action);
    }
    Ok(read.remove(0))
}

/// Whether two results are the same, up to the rounding of a sum that was taken in another order.
///
/// # Errors
///
/// If they are not, saying what differs.
pub fn same(expected: &ModelFrame, found: &ModelFrame) -> Result<(), String> {
    let cells = expected.cells();
    if cells > 0 && expected.ragged != found.ragged {
        return Err(format!(
            "lists {:?}, and not {:?}",
            found.ragged, expected.ragged
        ));
    }
    if cells > 0 && expected.extents != found.extents {
        return Err(format!(
            "extents {:?}, and not {:?}",
            found.extents, expected.extents
        ));
    }
    if !expected.fields.keys().eq(found.fields.keys()) {
        return Err(format!("fields {:?}", found.fields.keys()));
    }
    for (name, expected) in &expected.fields {
        let (ModelField::Values(expected), ModelField::Values(found)) =
            (expected, &found.fields[name])
        else {
            return Err(format!("{name} is an index field"));
        };
        let near = |(a, b): (&Value, &Value)| match (a, b) {
            (Value::Float64(a), Value::Float64(b)) => {
                a == b || (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-9 * a.abs().max(1.0)
            }
            _ => a == b,
        };
        if expected.len() != found.len() || !expected.iter().zip(found).all(near) {
            return Err(format!("{name}: {found:?}, and not {expected:?}"));
        }
    }
    Ok(())
}

/// A dataset with 5 rows, and sites that have the key of the rows.
pub fn with_sites() -> Dataset {
    let datasets = (1..).map(|step| {
        let numbers = (0..300).map(|i| if i == 0 { 5 } else { i * step });
        dataset(&mut Choices::new(numbers.collect()))
    });
    let mut suited = datasets.filter(|dataset| {
        let keys = [&dataset.rows, &dataset.sites].map(|frame| frame.unique_key());
        let [Ok(rows), Ok(sites)] = keys else {
            return false;
        };
        let (_, sites_row) = dataset.sites.only_role().expect("it has rows only");
        rows.len() == 1 && sites.len() == 1 && dataset.coordinates(sites_row) > 2
    });
    suited.next().expect("the steps are not bounded")
}
