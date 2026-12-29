//! The sparse frames of a VDS: cutting them into strips, and reading them by strip.
//!
//! A strip is a stretch of the genome. It has the rows whose locus is in it, the calls at those rows, and
//! what the reference blocks cover of it. So two frames meet strip by strip, and no row of a strip needs
//! anything from another.

use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Int32Array, Int64Array, RecordBatch, UInt64Array};
use arrow::compute::take;
use arrow::datatypes::{ArrowPrimitiveType, Int32Type, Int64Type};
use datafusion::catalog::TableProvider;
use datafusion::common::{DataFusionError, exec_err};
use hail_core::frames::{Cuts, Dimension, Domain, Frame};
use hail_core::layout::{
    self, COORDINATE, Coord, Layout, Level, Rows, Stored, StoredField, schema,
};
use hail_core::types::{HailType, Name, Value};
use serde::{Deserialize, Serialize};

use super::{
    Description, InLists, InRanges, NewDataset, Result, StorageError, StoredDataset, named,
};

/// The column that has the number of the strip.
pub(super) const STRIP: &str = "strip";

/// What `dataset.json` holds of the strips.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Strips {
    /// The dimension that the strips have the rows of.
    pub(super) rows: Name,
    cols: Name,
    genome: Name,
    contig: Name,
    /// The number of loci.
    length: i32,
    /// The first locus of each strip but the first one.
    edges: Vec<i32>,
    /// Over the rows and the columns.
    calls: SparseFrame,
    /// Over the genome and the columns.
    reference: SparseFrame,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SparseFrame {
    name: Name,
    /// The field that is true where something is stored. It has no column.
    flag: Name,
    #[serde(with = "super::fields")]
    fields: Vec<(Name, HailType)>,
    /// How many rows its files have.
    stored: usize,
}

/// The calls and the reference data of a VDS to write.
#[derive(Clone, Debug)]
pub struct NewStrips {
    /// The dimension that is cut. The first field of its key is a locus.
    pub rows: Name,
    pub cols: Name,
    pub genome: (Name, Domain),
    /// The first locus of each strip but the first one, which starts with the contig.
    pub edges: Vec<i32>,
    pub calls: NewSparse,
    pub reference: NewSparse,
}

/// A sparse frame to write, in any order.
#[derive(Clone, Debug)]
pub struct NewSparse {
    pub name: Name,
    /// The field that is true where something is stored, and is not among `fields`.
    pub flag: Name,
    pub fields: Vec<(Name, HailType)>,
    /// The number of the column, the number of the row or the ends of the run, and the fields. The
    /// columns are called as in a layout.
    pub stored: RecordBatch,
}

impl Strips {
    /// The calls and then the reference data, with the dimension that a coordinate of each is of.
    fn frames(&self) -> [(&SparseFrame, (&Name, Coord)); 2] {
        [
            (&self.calls, (&self.rows, Coord::Flat)),
            (&self.reference, (&self.genome, Coord::Run)),
        ]
    }

    /// A row for each column that has something in a strip, with lists. The files have a row for each call and
    /// each run, which is the same [`unnested`](Layout::unnested).
    fn layout(&self, frame: &SparseFrame, along: (&Name, Coord)) -> Layout {
        let nested = vec![(along.0.clone(), Level::Sparse(along.1))];
        let field = |(name, ty): &(Name, HailType)| StoredField {
            name: name.clone(),
            value: ty.clone(),
            nested: nested.clone(),
            fill: Some(Value::NA),
            stored: Stored::Column,
        };
        let flag = StoredField {
            name: frame.flag.clone(),
            value: HailType::Bool,
            nested: nested.clone(),
            fill: Some(Value::Bool(false)),
            stored: Stored::Constant(Value::Bool(true)),
        };
        Layout {
            top: vec![
                (STRIP.into(), Coord::Position),
                (self.cols.clone(), Coord::Position),
            ],
            rows: Rows::Some,
            fields: frame.fields.iter().map(field).chain([flag]).collect(),
        }
    }

    pub(super) fn check(&self, description: &Description) -> Result<()> {
        for dimension in [&self.rows, &self.cols] {
            if !description.dimensions.contains_key(dimension) {
                return Err(StorageError::NoCoordinates(dimension.clone()));
            }
        }
        let mut taken: Vec<&Name> = description.dimensions.keys().collect();
        taken.extend(description.frames.keys());
        for (frame, along) in self.frames() {
            layout::validate(&self.layout(frame, along))?;
            // Each has a directory with its name.
            if taken.contains(&&frame.name) {
                return Err(not_in_strips(&frame.name, "its name is taken"));
            }
            taken.push(&frame.name);
        }
        Ok(())
    }
}

fn not_in_strips(name: &Name, why: impl Into<String>) -> StorageError {
    StorageError::NotInStrips(name.clone(), why.into())
}

/// Row `from` of a sparse frame, or a part of it: its strip, its column, and where it starts and ends.
#[derive(Clone, Copy, Debug)]
struct Piece {
    strip: usize,
    col: i64,
    start: i64,
    end: i64,
    from: u64,
}

/// The two sparse frames with their files, one for each strip.
pub(super) fn cut(new: &NewStrips, dataset: &NewDataset) -> Result<(Strips, FilesOfFrames)> {
    let sparse = |new: &NewSparse| SparseFrame {
        name: new.name.clone(),
        flag: new.flag.clone(),
        fields: new.fields.clone(),
        stored: 0,
    };
    let (genome, domain) = &new.genome;
    let mut strips = Strips {
        rows: new.rows.clone(),
        cols: new.cols.clone(),
        genome: genome.clone(),
        contig: domain.contig.clone(),
        length: domain.length,
        edges: new.edges.clone(),
        calls: sparse(&new.calls),
        reference: sparse(&new.reference),
    };
    let first_rows = check_rows(&strips, dataset)?;
    let count = |dimension: &Name| -> Result<i64> {
        let files = dataset.files.get(dimension);
        let files = files.ok_or_else(|| StorageError::NoCoordinates(dimension.clone()))?;
        Ok(to_i64(files.iter().map(RecordBatch::num_rows).sum()))
    };
    let (rows, cols) = (count(&new.rows)?, count(&new.cols)?);

    let calls = Piece::of_calls(&strips, &new.calls, &first_rows, rows)?;
    let blocks = Piece::of_blocks(&strips, &new.reference)?;
    let mut files = Vec::new();
    let stored = [calls.len(), blocks.len()];
    let news = [(&new.calls, calls), (&new.reference, blocks)];
    for ((frame, along), (new, mut pieces)) in strips.frames().into_iter().zip(news) {
        if let Some(piece) = pieces.iter().find(|piece| !(0..cols).contains(&piece.col)) {
            let why = format!("there is no column {}", piece.col);
            return Err(not_in_strips(&frame.name, why));
        }
        pieces.sort_unstable_by_key(|piece| (piece.strip, piece.col, piece.start));
        let overlap = |two: &&[Piece]| {
            let same = (two[0].strip, two[0].col) == (two[1].strip, two[1].col);
            same && two[1].start < two[0].end
        };
        if let Some(two) = pieces.windows(2).find(overlap) {
            let why = format!("column {} has two of them at {}", two[1].col, two[1].start);
            return Err(not_in_strips(&frame.name, why));
        }
        let layout = strips.layout(frame, along).unnested();
        let of_strip = (0..first_rows.len()).map(|strip| {
            let start = pieces.partition_point(|piece| piece.strip < strip);
            let end = pieces.partition_point(|piece| piece.strip <= strip);
            file(&layout, new, &pieces[start..end])
        });
        files.push((frame.name.clone(), of_strip.collect::<Result<_>>()?));
    }
    [strips.calls.stored, strips.reference.stored] = stored;
    Ok((strips, files))
}

type FilesOfFrames = Vec<(Name, Vec<RecordBatch>)>;

fn to_i64(number: usize) -> i64 {
    i64::try_from(number).expect("a row number")
}

/// The number of the first row of each strip. It is an error if a row is in a strip that does not have its
/// locus. A row with no locus is in the last one, since `NA` is last.
fn check_rows(strips: &Strips, dataset: &NewDataset) -> Result<Vec<i64>> {
    let rows = &strips.rows;
    let bad = |why: String| not_in_strips(rows, why);
    let ends = [1, strips.length];
    if !strips.edges.is_sorted_by(|a, b| a < b)
        || strips
            .edges
            .iter()
            .any(|edge| *edge <= ends[0] || *edge > ends[1])
    {
        return Err(bad(format!("{:?} are not edges", strips.edges)));
    }
    let files = dataset.files.get(rows);
    let files = files.ok_or_else(|| StorageError::NoCoordinates(rows.clone()))?;
    if files.len() != strips.edges.len() + 1 {
        let (files, strips) = (files.len(), strips.edges.len() + 1);
        return Err(bad(format!("{files} files for {strips} strips")));
    }
    let locus = dataset.keys.get(rows).and_then(|key| key.first());
    let locus = locus.ok_or_else(|| bad("they have no key".into()))?;
    let mut first_rows = Vec::new();
    let mut first = 0;
    for (strip, file) in files.iter().enumerate() {
        first_rows.push(to_i64(first));
        first += file.num_rows();
        let loci = named(file, locus)?;
        let loci = loci.as_primitive_opt::<Int32Type>();
        let loci = loci.ok_or_else(|| bad(format!("{locus} is not an int32")))?;
        for row in 0..loci.len() {
            let is_last = strip == strips.edges.len();
            let is_in = if loci.is_null(row) {
                is_last
            } else {
                let locus = loci.value(row);
                (strip == 0 || strips.edges[strip - 1] <= locus)
                    && (is_last || locus < strips.edges[strip])
            };
            if !is_in {
                let row = first - file.num_rows() + row;
                return Err(bad(format!("row {row} is not in the strip of its file")));
            }
        }
    }
    Ok(first_rows)
}

/// A column with a value on every row.
fn numbers<T: ArrowPrimitiveType>(new: &NewSparse, name: &str) -> Result<Vec<T::Native>> {
    let column = named(&new.stored, &name.into())?;
    let numbers = column.as_primitive_opt::<T>();
    let numbers = numbers.filter(|numbers| numbers.null_count() == 0);
    let wrong = || not_in_strips(&new.name, format!("{name} is not a coordinate on each row"));
    Ok(numbers.ok_or_else(wrong)?.values().to_vec())
}

impl Piece {
    fn of_calls(
        strips: &Strips,
        new: &NewSparse,
        first_rows: &[i64],
        rows: i64,
    ) -> Result<Vec<Piece>> {
        let cols = numbers::<Int64Type>(new, &strips.cols)?;
        let at = numbers::<Int64Type>(new, &strips.rows)?;
        let piece = |(from, (col, row)): (u64, (i64, i64))| {
            if !(0..rows).contains(&row) {
                return Err(not_in_strips(&new.name, format!("there is no row {row}")));
            }
            Ok(Piece {
                strip: first_rows.partition_point(|first| *first <= row) - 1,
                col,
                start: row,
                end: row + 1,
                from,
            })
        };
        (0..).zip(cols.into_iter().zip(at)).map(piece).collect()
    }

    /// The part of each block that is in each strip.
    fn of_blocks(strips: &Strips, new: &NewSparse) -> Result<Vec<Piece>> {
        let coordinate = Coord::Run.columns(&strips.genome);
        let cols = numbers::<Int64Type>(new, &strips.cols)?;
        let from = numbers::<Int32Type>(new, &coordinate[0].0)?;
        let to = numbers::<Int32Type>(new, &coordinate[1].0)?;
        let mut pieces = Vec::new();
        for (row, (col, (lo, hi))) in (0..).zip(cols.into_iter().zip(from.into_iter().zip(to))) {
            if lo < 1 || lo >= hi || hi - 1 > strips.length {
                let why = format!("{lo} to {hi} is not a stretch of the contig");
                return Err(not_in_strips(&new.name, why));
            }
            let first = strips.edges.partition_point(|edge| *edge <= lo);
            let last = strips.edges.partition_point(|edge| *edge < hi);
            for strip in first..=last {
                let start = strip.checked_sub(1).map_or(lo, |i| lo.max(strips.edges[i]));
                let end = strips.edges.get(strip).map_or(hi, |edge| hi.min(*edge));
                pieces.push(Piece {
                    strip,
                    col,
                    start: start.into(),
                    end: end.into(),
                    from: row,
                });
            }
        }
        Ok(pieces)
    }
}

/// The file of one strip, with a row for each piece.
fn file(layout: &Layout, new: &NewSparse, pieces: &[Piece]) -> Result<RecordBatch> {
    let number = |of: fn(&Piece) -> i64| -> ArrayRef {
        Arc::new(Int64Array::from_iter_values(pieces.iter().map(of)))
    };
    let locus = |of: fn(&Piece) -> i64| -> ArrayRef {
        let loci = pieces.iter().map(of);
        let loci = loci.map(|locus| i32::try_from(locus).expect("it was one"));
        Arc::new(Int32Array::from_iter_values(loci))
    };
    let mut columns = vec![
        number(|piece| to_i64(piece.strip)),
        number(|piece| piece.col),
    ];
    match layout.top.last() {
        Some((_, Coord::Run)) => {
            columns.extend([locus(|piece| piece.start), locus(|piece| piece.end)]);
        }
        _ => columns.push(number(|piece| piece.start)),
    }
    let rows = UInt64Array::from_iter_values(pieces.iter().map(|piece| piece.from));
    for (name, _) in &new.fields {
        columns.push(take(&named(&new.stored, name)?, &rows, None)?);
    }
    Ok(RecordBatch::try_new(schema(layout).into(), columns)?)
}

impl StoredDataset {
    /// The calls or the reference data of a VDS, with the field that says where there is something.
    pub(super) fn sparse_frame(&self, name: &str) -> Option<Result<Frame>> {
        let strips = self.description.strips.as_ref()?;
        let frames = strips.frames().into_iter();
        let (sparse, (_, coord)) = frames.into_iter().find(|(frame, _)| *frame.name == *name)?;
        let along = if coord == Coord::Run {
            let domain = Domain {
                contig: strips.contig.clone(),
                length: strips.length,
            };
            let genome = Dimension::continuous(&strips.genome, domain);
            (strips.genome.clone(), genome)
        } else {
            (strips.rows.clone(), self.dimension(&strips.rows))
        };
        let cols = (strips.cols.clone(), self.dimension(&strips.cols));
        let mut fields = sparse.fields.clone();
        fields.push((sparse.flag.clone(), HailType::Bool));
        let frame = Frame::read(&self.source, name, [along, cols].into(), fields);
        Some(frame.map_err(StorageError::from))
    }

    /// How many strips a VDS has, or `None` if this is not one.
    pub fn strips(&self) -> Option<usize> {
        let strips = self.description.strips.as_ref()?;
        Some(strips.edges.len() + 1)
    }

    /// How long the lists of its calls or its reference data are, on average.
    pub(super) fn length(&self, name: &Name) -> usize {
        let Some(strips) = &self.description.strips else {
            return 1;
        };
        let mut frames = strips.frames().into_iter();
        let stored = frames.find(|(frame, _)| frame.name == *name);
        let stored = stored.map_or(0, |(frame, _)| frame.stored);
        let lists = self.description.dimensions[&strips.cols].count * (strips.edges.len() + 1);
        stored.div_ceil(lists.max(1)).max(1)
    }

    /// The layout of what a scan of the rows of a VDS, its calls or its reference data gives, by name.
    pub(super) fn strips_layout(&self, name: &Name) -> Option<Layout> {
        let strips = self.description.strips.as_ref()?;
        let mut frames = strips.frames().into_iter();
        let sparse = frames.find(|(frame, _)| frame.name == *name);
        match sparse {
            Some((frame, along)) => Some(strips.layout(frame, along)),
            None => (*name == strips.rows).then(|| self.description.layout(name)),
        }
    }

    /// The rows of a VDS, its calls or its reference data by name, and the layout they are given in. Partition `i`
    /// has the strips from `cuts[i - 1]` up to `cuts[i]`, whole.
    pub fn in_strips(
        &self,
        name: &Name,
        cuts: &[usize],
    ) -> Result<(Layout, Arc<dyn TableProvider>), DataFusionError> {
        let strips = self.description.strips.as_ref();
        let (Some(strips), Some(layout)) = (strips, self.strips_layout(name)) else {
            return exec_err!("{name} is not stored in strips");
        };
        let files = layout.unnested();
        // The end of a run says nothing about the order.
        let end = Coord::Run.columns(&strips.genome).remove(1).0;
        let key = files.coordinates().into_iter();
        let key: Vec<(Name, HailType)> = key.filter(|(name, _)| *name != end).collect();
        let sorted_by: Vec<&str> = key.iter().map(|(name, _)| name.as_ref()).collect();
        let table = self.files(name, &files, &sorted_by)?;
        let number = |strip: usize| vec![Value::Int64(to_i64(strip))];
        debug_assert_eq!(key[0], (STRIP.into(), COORDINATE));
        let table = InRanges {
            table,
            ends: (0..=strips.edges.len())
                .map(|strip| Some([number(strip), number(strip)]))
                .collect(),
            cuts: Cuts {
                by: vec![STRIP.into()],
                at: cuts.iter().map(|cut| number(*cut)).collect(),
            },
            key,
            lists: (!layout.sparse().is_empty()).then(|| InLists {
                by: layout.top.len(),
                schema: schema(&layout).into(),
            }),
        };
        Ok((layout, Arc::new(table)))
    }
}
