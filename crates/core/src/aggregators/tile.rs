//! `first` for each cell of a tile, where an input row has values for one column of the tile, in a list. Each
//! is for some rows of the tile, one after another.
//!
//! A tile is held so that those cells are next to each other, and is turned when the result is made. Each
//! group has its own tile, so that groups can be handed over as they are done.

use std::array::from_fn;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, BooleanArray, BooleanBufferBuilder, ListArray, PrimitiveArray,
};
use arrow::buffer::{BooleanBuffer, NullBuffer, OffsetBuffer};
use arrow::datatypes::{Float32Type, Float64Type, Int32Type, Int64Type};

use super::first::{PRESENCE, sent};
use super::{AggError, AggProperties, AggSignature, Aggregator, GroupedState, Groups};
use crate::flat::Flat;
use crate::types::{HailType, Value, list_field};

/// The first value that is sent to each cell of a tile, as a list along the columns for each row of it.
/// A cell that is sent none is `NA`. It is `None` for a type whose values do not all have one size.
///
/// The arguments are `from`, `to`, `rows`, `col`, `cols`, all of `int64`, and the values. `from`, `to` and the
/// values are lists of one length. A value is sent to the rows of the tile from its `from` up to its `to`,
/// and not that one, in the column `col`. If one of its two is `NA`, it is not sent, and an input row where a
/// list or one of the other three is `NA` changes nothing. The input rows of a group agree on `rows` and
/// `cols`, which say how large its tile is, also if their lists are empty.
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
    let places = HailType::array(HailType::Int64);
    let mut args = vec![places.clone(), places];
    args.extend([const { HailType::Int64 }; 3]);
    args.push(HailType::array(ty.clone()));
    Some(Arc::new(TileOfFirst {
        state,
        signature: AggSignature {
            args,
            // The values, and which cells have one.
            state: vec![of(ty), of(&HailType::Bool)],
            result: of(ty),
        },
        ty: ty.clone(),
    }))
}

#[derive(Debug)]
struct TileOfFirst {
    state: fn(&HailType) -> Box<dyn GroupedState>,
    signature: AggSignature,
    ty: HailType,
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
        (self.state)(&self.ty)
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

/// The bits of a word, which are the cells of this many rows in one column.
const WORD: usize = 64;

/// A value that a tile can hold.
trait Cell: Copy + Send + Sync + 'static {
    /// The values of whole words.
    type Words: Send + Sync;

    fn read(column: &ArrayRef) -> Cow<'_, [Self]>;

    /// Words that were given no value.
    fn words(count: usize) -> Self::Words;

    /// Give the cells of a word that have a bit in `cells` this value.
    fn fill(words: &mut Self::Words, word: usize, cells: u64, value: Self);

    /// The values of the tiles, one after another, each row by row.
    fn array(tiles: Vec<Tile<Self>>, nulls: Option<NullBuffer>) -> ArrayRef;
}

macro_rules! cell {
    ($native:ty, $arrow:ty) => {
        impl Cell for $native {
            type Words = Vec<$native>;

            fn read(column: &ArrayRef) -> Cow<'_, [Self]> {
                Cow::Borrowed(column.as_primitive::<$arrow>().values())
            }

            fn words(count: usize) -> Vec<$native> {
                vec![Default::default(); count * WORD]
            }

            fn fill(words: &mut Vec<$native>, word: usize, cells: u64, value: $native) {
                let values = &mut words[word * WORD..][..WORD];
                // A stretch, unless some of its cells had a value.
                let start = cells.trailing_zeros() as usize;
                let count = cells.count_ones() as usize;
                let is_stretch = (cells >> start).trailing_ones() as usize == count;
                if is_stretch {
                    values[start..start + count].fill(value);
                } else {
                    ones(cells).for_each(|i| values[i] = value);
                }
            }

            fn array(tiles: Vec<Tile<$native>>, nulls: Option<NullBuffer>) -> ArrayRef {
                let mut tiles = tiles.into_iter().map(Tile::into_rows);
                // The usual case is one tile, whose values stay where they are.
                let mut values = tiles.next().unwrap_or_default();
                tiles.for_each(|tile| values.extend(tile));
                Arc::new(PrimitiveArray::<$arrow>::new(values.into(), nulls))
            }
        }
    };
}

cell!(i32, Int32Type);
cell!(i64, Int64Type);
cell!(f32, Float32Type);
cell!(f64, Float64Type);

impl Cell for bool {
    type Words = Vec<u64>;

    fn read(column: &ArrayRef) -> Cow<'_, [bool]> {
        Cow::Owned(column.as_boolean().values().iter().collect())
    }

    fn words(count: usize) -> Vec<u64> {
        vec![0; count]
    }

    fn fill(words: &mut Vec<u64>, word: usize, cells: u64, value: bool) {
        if value {
            words[word] |= cells;
        }
    }

    fn array(tiles: Vec<Tile<bool>>, nulls: Option<NullBuffer>) -> ArrayRef {
        Arc::new(BooleanArray::new(bits(&tiles, |tile| &tile.values), nulls))
    }
}

/// Its rows are in blocks, of as many as a word has bits. A block has a word for each column, one after
/// another. So the rows that an input row is sent to are next to each other, as far as they are in one
/// block, and a block can be turned in place.
struct Tile<T: Cell> {
    rows: usize,
    cols: usize,
    values: T::Words,
    /// The cells that were sent a value.
    found: Vec<u64>,
    /// The cells whose value is not `NA`.
    valid: Vec<u64>,
}

impl<T: Cell> Tile<T> {
    fn new(rows: usize, cols: usize) -> Tile<T> {
        let words = rows.div_ceil(WORD) * cols;
        Tile {
            rows,
            cols,
            values: T::words(words),
            found: vec![0; words],
            valid: vec![0; words],
        }
    }

    /// Give the cells of a column that have no value yet this one.
    fn fill(&mut self, rows: Range<usize>, col: usize, value: Option<T>) {
        let mut start = rows.start;
        while start < rows.end {
            let (block, bit) = (start / WORD, start % WORD);
            let end = rows.end.min((block + 1) * WORD);
            let word = block * self.cols + col;
            let cells = (u64::MAX >> (WORD - (end - start))) << bit;
            let new = cells & !self.found[word];
            self.found[word] |= new;
            if let Some(value) = value
                && new != 0
            {
                self.valid[word] |= new;
                T::fill(&mut self.values, word, new, value);
            }
            start = end;
        }
    }
}

impl<V: Copy, T: Cell<Words = Vec<V>>> Tile<T> {
    /// The values row by row, where there is one for each cell.
    fn into_rows(self) -> Vec<V> {
        // This many columns and the rows of a block are in the processor's cache together.
        const COLUMNS: usize = 16;
        let Tile {
            rows,
            cols,
            mut values,
            ..
        } = self;
        if cols == 0 {
            return values;
        }
        let mut block = Vec::with_capacity(WORD * cols);
        for to in values.chunks_mut(WORD * cols) {
            block.clear();
            block.extend_from_slice(to);
            for start in (0..cols).step_by(COLUMNS) {
                let part = start..cols.min(start + COLUMNS);
                let from = &block[part.start * WORD..part.end * WORD];
                for (row, to) in to.chunks_mut(cols).enumerate() {
                    for (to, col) in to[part.clone()].iter_mut().zip(from.chunks(WORD)) {
                        *to = col[row];
                    }
                }
            }
        }
        values.truncate(rows * cols);
        values
    }
}

/// One bit for each cell of the tiles, each row by row.
fn bits<T: Cell>(tiles: &[Tile<T>], of: impl Fn(&Tile<T>) -> &[u64]) -> BooleanBuffer {
    let cells = tiles.iter().map(|tile| tile.rows * tile.cols).sum();
    let mut all = BooleanBufferBuilder::new(cells);
    for tile in tiles {
        let of_a_row = tile.cols.div_ceil(WORD).max(1);
        let mut turned = vec![0_u8; WORD * of_a_row * 8];
        for (block, words) in of(tile).chunks(tile.cols.max(1)).enumerate() {
            for (part, words) in words.chunks(WORD).enumerate() {
                let mut square = [0; WORD];
                square[..words.len()].copy_from_slice(words);
                transpose(&mut square);
                for (row, word) in turned.chunks_mut(of_a_row * 8).zip(square) {
                    row[part * 8..][..8].copy_from_slice(&word.to_le_bytes());
                }
            }
            let rows = WORD.min(tile.rows - block * WORD);
            for row in turned.chunks(of_a_row * 8).take(rows) {
                all.append_packed_range(0..tile.cols, row);
            }
        }
    }
    all.finish()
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

struct Tiles<T: Cell> {
    ty: HailType,
    /// One for each group that a row has reached.
    tiles: Vec<Option<Tile<T>>>,
}

impl<T: Cell> Tiles<T> {
    /// The tile of a group. The first row that reaches it says how large it is.
    fn tile(&mut self, group: usize, rows: usize, cols: usize) -> Result<&mut Tile<T>, AggError> {
        let cells = rows.checked_mul(cols);
        if cells.is_none_or(|cells| i32::try_from(cells).is_err()) {
            return Err(AggError::TileTooLarge(rows, cols));
        }
        let tile = self.tiles[group].get_or_insert_with(|| Tile::new(rows, cols));
        if (tile.rows, tile.cols) != (rows, cols) {
            return Err(AggError::TilesDiffer(tile.rows, tile.cols, rows, cols));
        }
        Ok(tile)
    }

    fn resize(&mut self, num_groups: usize) {
        self.tiles.resize_with(num_groups, || None);
    }

    /// Take the tiles out: one bit for each cell that was sent a value, if `with_found`, and the values.
    fn take(&mut self, num_groups: usize, with_found: bool) -> (Option<ArrayRef>, ArrayRef) {
        self.resize(num_groups);
        let tiles = std::mem::take(&mut self.tiles);
        let size =
            |tile: &Option<Tile<T>>| tile.as_ref().map_or((0, 0), |tile| (tile.rows, tile.cols));
        let sizes: Vec<(usize, usize)> = tiles.iter().map(size).collect();
        let tiles: Vec<Tile<T>> = tiles.into_iter().flatten().collect();
        let found = with_found.then(|| {
            let found = BooleanArray::new(bits(&tiles, |tile| &tile.found), None);
            lists(&HailType::Bool, &sizes, Arc::new(found))
        });
        let nulls = NullBuffer::new(bits(&tiles, |tile| &tile.valid));
        let values = T::array(tiles, Some(nulls).filter(|nulls| nulls.null_count() > 0));
        (found, lists(&self.ty, &sizes, values))
    }
}

/// One value for each cell as a list for each row, and those as a list for each group. A size is the
/// number of rows, and of columns.
pub(super) fn lists(ty: &HailType, sizes: &[(usize, usize)], cells: ArrayRef) -> ArrayRef {
    let cols = sizes.iter();
    let cols = cols.flat_map(|&(rows, cols)| std::iter::repeat_n(cols, rows));
    let of_cols = OffsetBuffer::from_lengths(cols);
    let of_cols: ArrayRef = Arc::new(ListArray::new(list_field(ty), of_cols, cells, None));
    let of_rows = OffsetBuffer::from_lengths(sizes.iter().map(|(rows, _)| *rows));
    let field = list_field(&HailType::array(ty.clone()));
    Arc::new(ListArray::new(field, of_rows, of_cols, None))
}

impl<T: Cell> GroupedState for Tiles<T> {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let Flat {
            elements,
            offsets,
            nulls: no_list,
        } = Flat::new([&args[0], &args[1], &args[5]])?;
        let [from, to] = from_fn(|i| elements[i].as_primitive::<Int64Type>());
        let of_row = [2, 3, 4].map(|i| args[i].as_primitive::<Int64Type>());
        let values = T::read(&elements[2]);
        let is_sent = sent(weights)?;
        let has_no_list = |row| no_list.as_ref().is_some_and(|nulls| nulls.is_null(row));
        let can_be_na = from.null_count() + to.null_count() > 0;
        let nulls = elements[2].nulls();
        self.resize(num_groups.max(self.tiles.len()));
        for (row, &group) in groups.of_each_value().iter().enumerate() {
            if has_no_list(row) || of_row.iter().any(|column| column.is_null(row)) {
                continue;
            }
            let [rows, col, cols] = of_row.map(|column| column.value(row));
            let (rows, cols) = (extent(rows)?, extent(cols)?);
            let tile = self.tile(group, rows, cols)?;
            if !is_sent(row) {
                continue;
            }
            for i in
                offsets[row].cast_unsigned() as usize..offsets[row + 1].cast_unsigned() as usize
            {
                let (start, end) = (from.values()[i], to.values()[i]);
                if start < end && !(can_be_na && (from.is_null(i) || to.is_null(i))) {
                    let is_valid = nulls.is_none_or(|nulls| nulls.is_valid(i));
                    let value = is_valid.then(|| values[i]);
                    let range = place(start, rows)?..place(end - 1, rows)? + 1;
                    tile.fill(range, place(col, cols)?, value);
                }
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
        let (found, values) = self.take(num_groups, true);
        [values].into_iter().chain(found).collect()
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        self.take(num_groups, false).1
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
