//! `first` for each cell of a tile, where an input row is a value for some rows of the tile, one after
//! another, in one of its columns.
//!
//! Those cells are next to each other if a tile is held column by column, so it is, until the result is
//! made. Each group has its own tile, so that groups can be handed over as they are done.

use std::array::from_fn;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, ArrowPrimitiveType, AsArray, BooleanArray, BooleanBufferBuilder, ListArray,
    PrimitiveArray,
};
use arrow::buffer::{BooleanBuffer, NullBuffer, OffsetBuffer};
use arrow::datatypes::{Float32Type, Float64Type, Int32Type, Int64Type};

use super::first::{PRESENCE, sent};
use super::{AggError, AggProperties, AggSignature, Aggregator, GroupedState, Groups};
use crate::types::{HailType, Value, list_field};

/// The first value that is sent to each cell of a tile, as a list along the columns for each row of it.
/// A cell that is sent none is `NA`. It is `None` for a type whose values do not all have one size.
///
/// The arguments are `from`, `to`, `rows`, `col`, `cols`, all `int64`, and the value. It is sent to the
/// rows of the tile from `from` up to `to`, and not that one, in the column `col`. If any of the five is
/// `NA`, the input row changes nothing. The input rows of a group agree on `rows` and `cols`, which
/// say how large its tile is.
pub fn tile_of_first(ty: &HailType) -> Option<Arc<dyn Aggregator>> {
    let state: fn(&HailType) -> Box<dyn GroupedState> = match ty {
        HailType::Int32 | HailType::Call => tiles::<i32>,
        HailType::Int64 => tiles::<i64>,
        HailType::Float32 => tiles::<f32>,
        HailType::Float64 => tiles::<f64>,
        HailType::Bool => tiles::<bool>,
        _ => return None,
    };
    let of = |ty: &HailType| HailType::array(HailType::array(ty.clone()));
    let mut args = vec![HailType::Int64; 5];
    args.push(ty.clone());
    Some(Arc::new(TileOfFirst {
        state,
        signature: AggSignature {
            args,
            // The values, and which cells have one.
            state: vec![of(ty), of(&HailType::Bool)],
            result: of(ty),
        },
    }))
}

#[derive(Debug)]
struct TileOfFirst {
    state: fn(&HailType) -> Box<dyn GroupedState>,
    signature: AggSignature,
}

impl Aggregator for TileOfFirst {
    fn signature(&self) -> &AggSignature {
        &self.signature
    }

    fn properties(&self) -> AggProperties {
        AggProperties {
            commutative: false,
            scalars: PRESENCE,
            skips: vec![],
        }
    }

    fn state(&self) -> Box<dyn GroupedState> {
        (self.state)(&self.signature.args[5])
    }

    fn empty(&self) -> Value {
        Value::Array(vec![])
    }
}

fn tiles<T: Cell>(ty: &HailType) -> Box<dyn GroupedState> {
    Box::new(Tiles::<T> {
        ty: ty.clone(),
        tiles: vec![],
    })
}

/// A value that a tile holds as it is.
trait Cell: Copy + Default + Send + Sync + 'static {
    fn read(column: &ArrayRef) -> Cow<'_, [Self]>;
    fn array(values: Vec<Self>, nulls: Option<NullBuffer>) -> ArrayRef;
}

macro_rules! cell {
    ($native:ty, $arrow:ty) => {
        impl Cell for $native {
            fn read(column: &ArrayRef) -> Cow<'_, [Self]> {
                Cow::Borrowed(column.as_primitive::<$arrow>().values())
            }

            fn array(values: Vec<Self>, nulls: Option<NullBuffer>) -> ArrayRef {
                primitive::<$arrow>(values, nulls)
            }
        }
    };
}

cell!(i32, Int32Type);
cell!(i64, Int64Type);
cell!(f32, Float32Type);
cell!(f64, Float64Type);

fn primitive<T: ArrowPrimitiveType>(values: Vec<T::Native>, nulls: Option<NullBuffer>) -> ArrayRef {
    Arc::new(PrimitiveArray::<T>::new(values.into(), nulls))
}

impl Cell for bool {
    fn read(column: &ArrayRef) -> Cow<'_, [bool]> {
        Cow::Owned(column.as_boolean().values().iter().collect())
    }

    fn array(values: Vec<bool>, nulls: Option<NullBuffer>) -> ArrayRef {
        Arc::new(BooleanArray::new(BooleanBuffer::from(values), nulls))
    }
}

/// The bits of a word, which are the cells of this many rows in one column.
const WORD: usize = 64;

/// Its columns are one after another, and each starts at a word.
struct Tile<T> {
    rows: usize,
    cols: usize,
    /// The words of a column.
    words: usize,
    values: Vec<T>,
    /// The cells that were sent a value.
    found: Vec<u64>,
    /// The cells whose value is not `NA`.
    valid: Vec<u64>,
}

impl<T: Cell> Tile<T> {
    fn new(rows: usize, cols: usize) -> Tile<T> {
        let words = rows.div_ceil(WORD);
        Tile {
            rows,
            cols,
            words,
            values: vec![T::default(); words * WORD * cols],
            found: vec![0; words * cols],
            valid: vec![0; words * cols],
        }
    }

    /// Give the cells of a column that have no value yet this one.
    fn fill(&mut self, rows: Range<usize>, col: usize, value: Option<T>) {
        let first = col * self.words * WORD;
        let (from, to) = (first + rows.start, first + rows.end);
        let mut start = from;
        while start < to {
            let (word, bit) = (start / WORD, start % WORD);
            let end = to.min((word + 1) * WORD);
            let bits = (u64::MAX >> (WORD - (end - start))) << bit;
            let new = bits & !self.found[word];
            self.found[word] |= new;
            if let Some(value) = value {
                self.valid[word] |= new;
                if new == bits {
                    self.values[start..end].fill(value);
                } else {
                    for i in ones(new) {
                        self.values[word * WORD + i] = value;
                    }
                }
            }
            start = end;
        }
    }

    /// Add the values to the end of `to`, row by row.
    fn push_values(&self, to: &mut Vec<T>) {
        // This many columns and the rows of a word are in the processor's cache together.
        const COLUMNS: usize = 16;
        let done = to.len();
        to.resize(done + self.rows * self.cols, T::default());
        let to = &mut to[done..];
        if self.cols == 0 {
            return;
        }
        for (block, to) in to.chunks_mut(WORD * self.cols).enumerate() {
            for start in (0..self.cols).step_by(COLUMNS) {
                let cols = start..self.cols.min(start + COLUMNS);
                for (row, to) in to.chunks_mut(self.cols).enumerate() {
                    for (to, col) in to[cols.clone()].iter_mut().zip(cols.clone()) {
                        *to = self.values[(col * self.words + block) * WORD + row];
                    }
                }
            }
        }
    }

    /// Add one bit for each cell to the end of `to`, row by row.
    fn push_bits(&self, bits: &[u64], to: &mut BooleanBufferBuilder) {
        let of_a_row = self.cols.div_ceil(WORD);
        let mut turned = vec![0_u64; WORD * of_a_row];
        for block in 0..self.words {
            for part in 0..of_a_row {
                let mut square = [0; WORD];
                let cols = part * WORD..self.cols.min((part + 1) * WORD);
                for (word, col) in square.iter_mut().zip(cols) {
                    *word = bits[col * self.words + block];
                }
                transpose(&mut square);
                for (row, word) in square.into_iter().enumerate() {
                    turned[row * of_a_row + part] = word.to_le();
                }
            }
            let rows = WORD.min(self.rows - block * WORD);
            for row in turned.chunks(of_a_row.max(1)).take(rows) {
                let bytes: Vec<u8> = row.iter().flat_map(|word| word.to_ne_bytes()).collect();
                to.append_packed_range(0..self.cols, &bytes);
            }
        }
    }
}

/// The places of the bits that are set.
fn ones(mut word: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let place = word.trailing_zeros() as usize;
        word &= word.wrapping_sub(1);
        (place < WORD).then_some(place)
    })
}

/// Bit `j` of word `i` becomes bit `i` of word `j`, by swapping halves, then quarters, and so on.
fn transpose(square: &mut [u64; WORD]) {
    let (mut size, mut mask) = (WORD / 2, u64::MAX >> (WORD / 2));
    while size > 0 {
        for i in (0..WORD).filter(|i| i & size == 0) {
            let other = i + size;
            let swapped = ((square[i] >> size) ^ square[other]) & mask;
            square[i] ^= swapped << size;
            square[other] ^= swapped;
        }
        size /= 2;
        mask ^= mask << size;
    }
}

struct Tiles<T> {
    ty: HailType,
    /// One for each group that a row has reached.
    tiles: Vec<Option<Tile<T>>>,
}

impl<T: Cell> Tiles<T> {
    /// The tile of a group. The first row that reaches it says how large it is.
    fn tile(&mut self, group: usize, rows: usize, cols: usize) -> Result<&mut Tile<T>, AggError> {
        let tile = self.tiles[group].get_or_insert_with(|| Tile::new(rows, cols));
        if (tile.rows, tile.cols) != (rows, cols) {
            return Err(AggError::TilesDiffer(tile.rows, tile.cols, rows, cols));
        }
        Ok(tile)
    }

    fn resize(&mut self, num_groups: usize) {
        self.tiles.resize_with(num_groups, || None);
    }

    /// The tiles that some row reached.
    fn reached(&self) -> impl Iterator<Item = &Tile<T>> {
        self.tiles.iter().flatten()
    }

    fn cells(&self) -> usize {
        self.reached().map(|tile| tile.rows * tile.cols).sum()
    }

    fn values(&self) -> ArrayRef {
        let mut values = Vec::with_capacity(self.cells());
        for tile in self.reached() {
            tile.push_values(&mut values);
        }
        let nulls = NullBuffer::new(self.bits(|tile| &tile.valid));
        T::array(values, Some(nulls).filter(|nulls| nulls.null_count() > 0))
    }

    fn bits(&self, of: impl Fn(&Tile<T>) -> &[u64]) -> BooleanBuffer {
        let mut bits = BooleanBufferBuilder::new(self.cells());
        for tile in self.reached() {
            tile.push_bits(of(tile), &mut bits);
        }
        bits.finish()
    }

    /// One value for each cell as a list for each row, and those as a list for each group.
    fn lists(&self, ty: &HailType, cells: ArrayRef) -> ArrayRef {
        let cols = self.reached();
        let cols = cols.flat_map(|tile| std::iter::repeat_n(tile.cols, tile.rows));
        let of_cols = OffsetBuffer::from_lengths(cols);
        let of_cols: ArrayRef = Arc::new(ListArray::new(list_field(ty), of_cols, cells, None));
        let of_rows = self.tiles.iter();
        let of_rows = of_rows.map(|tile| tile.as_ref().map_or(0, |tile| tile.rows));
        let of_rows = OffsetBuffer::from_lengths(of_rows);
        let field = list_field(&HailType::array(ty.clone()));
        Arc::new(ListArray::new(field, of_rows, of_cols, None))
    }
}

impl<T: Cell> GroupedState for Tiles<T> {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let (places, values) = args.split_at(5);
        let places: Vec<_> = places
            .iter()
            .map(|column| column.as_primitive::<Int64Type>())
            .collect();
        let (column, values) = (&values[0], T::read(&values[0]));
        let is_sent = sent(weights)?;
        self.resize(num_groups.max(self.tiles.len()));
        for (i, &group) in groups.of_each_value().iter().enumerate() {
            if places.iter().any(|column| column.is_null(i)) {
                continue;
            }
            let [from, to, rows, col, cols] = from_fn(|place| places[place].value(i));
            let (rows, cols) = (extent(rows)?, extent(cols)?);
            let tile = self.tile(group, rows, cols)?;
            if from < to && is_sent(i) {
                let value = column.is_valid(i).then(|| values[i]);
                let range = place(from, rows)?..place(to - 1, rows)? + 1;
                tile.fill(range, place(col, cols)?, value);
            }
        }
        Ok(())
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: Groups,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.resize(num_groups.max(self.tiles.len()));
        let [values, found] = [&states[0], &states[1]].map(|state| state.as_list::<i32>());
        for (i, &group) in groups.of_each_value().iter().enumerate() {
            let [values, found] = [values, found].map(|state| state.value(i));
            let [values, found] = [&values, &found].map(|state| state.as_list::<i32>());
            for row in 0..values.len() {
                let rows = values.len();
                let (values, found) = (values.value(row), found.value(row));
                let cells = T::read(&values);
                let tile = self.tile(group, rows, cells.len())?;
                for col in (0..cells.len()).filter(|&col| found.as_boolean().value(col)) {
                    let value = values.is_valid(col).then(|| cells[col]);
                    tile.fill(row..row + 1, col, value);
                }
            }
        }
        Ok(())
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        self.resize(num_groups);
        let found = BooleanArray::new(self.bits(|tile| &tile.found), None);
        let partial = vec![
            self.lists(&self.ty, self.values()),
            self.lists(&HailType::Bool, Arc::new(found)),
        ];
        self.tiles.clear();
        partial
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        self.resize(num_groups);
        let result = self.lists(&self.ty, self.values());
        self.tiles.clear();
        result
    }

    fn split(&mut self, first: usize) -> Option<Box<dyn GroupedState>> {
        let rest = self.tiles.split_off(first.min(self.tiles.len()));
        Some(Box::new(Tiles {
            ty: self.ty.clone(),
            tiles: std::mem::replace(&mut self.tiles, rest),
        }))
    }
}

fn extent(length: i64) -> Result<usize, AggError> {
    usize::try_from(length).map_err(|_| AggError::OutOfRange { place: 0, length })
}

fn place(place: i64, length: usize) -> Result<usize, AggError> {
    let found = usize::try_from(place).ok().filter(|place| *place < length);
    found.ok_or_else(|| AggError::OutOfRange {
        place,
        length: i64::try_from(length).unwrap_or(i64::MAX),
    })
}
