//! `dot`, the sum of `x * y`: the leaf, and its state for each cell of a tile, where an input row has the
//! `x` of every row of the tile and the `y` of every column.

use std::ops::Range;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Float64Array, ListArray};
use arrow::compute::kernels::numeric::mul_wrapping;
use arrow::datatypes::Float64Type;

use super::leaves::REAL;
use super::tile::lists;
use super::weights::Weights;
use super::{AggError, AggProperties, AggSignature, Aggregator, GroupedState, Groups, resolve};
use crate::tiles::{add_gram, add_half_gram, mirror};
use crate::types::{HailType, Value};

fn properties() -> AggProperties {
    AggProperties {
        commutative: true,
        scalars: REAL,
        skips: vec![Value::NA],
    }
}

/// The sum of the products `x * y` that are not `NA`.
pub(super) fn dot(args: &[HailType]) -> Option<Arc<dyn Aggregator>> {
    (args == [HailType::Float64, HailType::Float64]).then(|| {
        Arc::new(Dot(AggSignature {
            args: args.to_vec(),
            state: vec![HailType::Float64],
            result: HailType::Float64,
        })) as Arc<dyn Aggregator>
    })
}

#[derive(Debug)]
struct Dot(AggSignature);

impl Aggregator for Dot {
    fn signature(&self) -> &AggSignature {
        &self.0
    }

    fn properties(&self) -> AggProperties {
        properties()
    }

    fn state(&self) -> Box<dyn GroupedState> {
        let sum = resolve("sum", &[HailType::Float64]).expect("it is a leaf");
        Box::new(OfProducts(sum.state()))
    }

    fn empty(&self) -> Value {
        Value::Float64(0.0)
    }
}

/// The state of `sum`, which is given the products.
struct OfProducts(Box<dyn GroupedState>);

impl GroupedState for OfProducts {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let products = mul_wrapping(&args[0], &args[1]).expect("two columns of float64");
        self.0.update(&[products], groups, weights, num_groups)
    }

    fn merge(
        &mut self,
        states: &[ArrayRef],
        groups: Groups,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.0.merge(states, groups, num_groups)
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        self.0.partial(num_groups)
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        self.0.finish(num_groups)
    }
}

/// `dot` for each cell of a tile: a list along `y` for each place of `x`. The arguments are two lists of
/// `float64`, and the input rows of a group agree on how long each is. If a list is `NA`, the input row
/// changes nothing.
///
/// It is what `each` twice would give, if the first list were repeated for each place of the second.
pub fn tile_of_dot() -> Arc<dyn Aggregator> {
    let list = HailType::array(HailType::Float64);
    let tile = HailType::array(list.clone());
    Arc::new(TileOfDot(AggSignature {
        args: vec![list.clone(), list],
        state: vec![tile.clone()],
        result: tile,
    }))
}

#[derive(Debug)]
struct TileOfDot(AggSignature);

impl Aggregator for TileOfDot {
    fn signature(&self) -> &AggSignature {
        &self.0
    }

    fn properties(&self) -> AggProperties {
        properties()
    }

    fn state(&self) -> Box<dyn GroupedState> {
        Box::new(Products(vec![]))
    }

    fn empty(&self) -> Value {
        Value::Array(vec![])
    }
}

/// How many rows are multiplied at a time. With fewer, more time goes to reading and writing the tile than
/// to arithmetic. As many rows that are in memory one after another are multiplied where they are.
const AT_ONCE: usize = 256;

/// Which cells of a tile are computed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Computed {
    /// No row was added, so all of them are 0.
    None,
    /// Those up to the diagonal. `x` and `y` were the same in every row so far.
    Half,
    All,
}

/// The products of some rows, and the rows that are not multiplied yet.
struct Product {
    rows: usize,
    cols: usize,
    cells: Vec<f64>,
    x: Vec<f64>,
    y: Vec<f64>,
    waiting: usize,
    /// If it is half of them, `y` is empty.
    computed: Computed,
}

impl Product {
    fn new(rows: usize, cols: usize) -> Product {
        Product {
            rows,
            cols,
            cells: vec![0.0; rows * cols],
            x: vec![],
            y: vec![],
            waiting: 0,
            computed: Computed::None,
        }
    }

    /// Add a row whose `x` and `y` are the same.
    fn push_square(&mut self, x: impl Iterator<Item = f64>) {
        let is_half = self.is_half_with_square();
        let start = self.x.len();
        self.x.extend(x);
        if !is_half {
            self.y.extend_from_slice(&self.x[start..]);
        }
        self.pushed();
    }

    /// Whether half of the cells are enough after a row whose `x` and `y` are the same.
    fn is_half_with_square(&mut self) -> bool {
        if self.computed == Computed::None {
            self.computed = Computed::Half;
        }
        self.computed == Computed::Half
    }

    fn push(&mut self, x: impl Iterator<Item = f64>, y: impl Iterator<Item = f64>) {
        self.make_whole();
        self.x.extend(x);
        self.y.extend(y);
        self.pushed();
    }

    fn pushed(&mut self) {
        self.waiting += 1;
        if self.waiting == AT_ONCE {
            self.multiply();
        }
    }

    /// Add rows that are one after another in memory, with no `y` if it is the same as `x`.
    fn push_all(&mut self, x: &[f64], y: Option<&[f64]>, rows: usize) {
        match y {
            None if self.is_half_with_square() => add_half_gram(&mut self.cells, x, rows),
            None => add_gram(&mut self.cells, x, x, rows),
            Some(y) => {
                self.make_whole();
                add_gram(&mut self.cells, x, y, rows);
            }
        }
    }

    fn multiply(&mut self) {
        if self.computed == Computed::Half {
            add_half_gram(&mut self.cells, &self.x, self.waiting);
        } else {
            add_gram(&mut self.cells, &self.x, &self.y, self.waiting);
        }
        self.x.clear();
        self.y.clear();
        self.waiting = 0;
    }

    /// Compute every cell from now on.
    fn make_whole(&mut self) {
        if self.computed == Computed::Half {
            self.multiply();
            mirror(&mut self.cells, self.cols);
        }
        self.computed = Computed::All;
    }

    /// Add the products of one row that are not `NA`, one at a time.
    fn add_present(&mut self, x: &Float64Array, y: &Float64Array, factor: f64) {
        self.make_whole();
        if self.cols == 0 {
            return;
        }
        let present = |list: &Float64Array| list.iter().map(|v| v.map(|v| v * factor)).collect();
        let x: Vec<Option<f64>> = present(x);
        for (x, cells) in x.iter().zip(self.cells.chunks_mut(self.cols)) {
            for (y, cell) in y.iter().zip(cells) {
                if let (Some(x), Some(y)) = (x, y) {
                    *cell += x * y;
                }
            }
        }
    }

    fn finish(mut self) -> Vec<f64> {
        self.multiply();
        self.make_whole();
        self.cells
    }
}

/// One for each group that a row has reached.
struct Products(Vec<Option<Product>>);

impl Products {
    fn resize(&mut self, num_groups: usize) {
        let num_groups = num_groups.max(self.0.len());
        self.0.resize_with(num_groups, || None);
    }

    /// The tile of a group. The first row that reaches it says how large it is.
    fn tile(&mut self, group: usize, rows: usize, cols: usize) -> Result<&mut Product, AggError> {
        let cells = rows.checked_mul(cols);
        if cells.is_none_or(|cells| i32::try_from(cells).is_err()) {
            return Err(AggError::TileTooLarge(rows, cols));
        }
        let tile = self.0[group].get_or_insert_with(|| Product::new(rows, cols));
        if (tile.rows, tile.cols) != (rows, cols) {
            return Err(AggError::TilesDiffer(tile.rows, tile.cols, rows, cols));
        }
        Ok(tile)
    }
}

/// Some lists of a column, if they have one length and nothing is `NA`: that length, and their elements.
fn block(column: &ListArray, lists: Range<usize>) -> Option<(usize, &[f64])> {
    let values = column.values().as_primitive::<Float64Type>();
    if column.null_count() > 0 || values.null_count() > 0 {
        return None;
    }
    let ends = &column.value_offsets()[lists.start..=lists.end];
    let length = ends[1] - ends[0];
    if ends.windows(2).any(|pair| pair[1] - pair[0] != length) {
        return None;
    }
    let [from, to] = [ends[0], ends[lists.len()]].map(|end| end.cast_unsigned() as usize);
    Some((length.cast_unsigned() as usize, &values.values()[from..to]))
}

/// Whether two columns are the same memory.
fn are_one(x: &ArrayRef, y: &ArrayRef) -> bool {
    Arc::ptr_eq(x, y) || x.to_data().ptr_eq(&y.to_data())
}

/// The elements of a list that are not `NA`, with 0 for the others.
fn or_zero(list: &Float64Array) -> impl Iterator<Item = f64> {
    let nulls = list.nulls().filter(|nulls| nulls.null_count() > 0);
    let values = list.values().iter().enumerate();
    values.map(move |(i, value)| match nulls {
        Some(nulls) if nulls.is_null(i) => 0.0,
        _ => *value,
    })
}

/// Whether 0 in place of `NA` would change a sum: 0 times infinity or NaN is NaN.
fn spoils(x: &Float64Array, y: &Float64Array) -> bool {
    let has_na = [x, y].iter().any(|list| list.null_count() > 0);
    has_na
        && [x, y]
            .iter()
            .any(|list| or_zero(list).any(|value| !value.is_finite()))
}

impl GroupedState for Products {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let weights = Weights::<f64>::new(weights, REAL)?;
        let is_square = are_one(&args[0], &args[1]) && weights.factors.is_none();
        let [x, y] = [&args[0], &args[1]].map(|column| column.as_list::<i32>());
        self.resize(num_groups);
        let groups = groups.of_each_value();
        let mut end = 0;
        for run in groups.chunk_by(|a, b| a == b) {
            let rows = end..end + run.len();
            end = rows.end;
            if run.len() >= AT_ONCE
                && weights.factors.is_none()
                && weights.kept.is_none()
                && let [Some((height, xs)), Some((width, ys))] =
                    [x, y].map(|column| block(column, rows.clone()))
            {
                let tile = self.tile(run[0], height, width)?;
                tile.push_all(xs, (!is_square).then_some(ys), run.len());
                continue;
            }
            for i in rows {
                let group = groups[i];
                if x.is_null(i) || y.is_null(i) {
                    continue;
                }
                let [x, y] = [x, y].map(|column| elements(column, i));
                let tile = self.tile(group, x.len(), y.len())?;
                // A row that is not counted still says how large the tile is.
                let factor = weights.factors.as_ref().map_or(1.0, |factors| factors[i]);
                if weights.kept.as_ref().is_some_and(|kept| !kept.value(i)) || factor == 0.0 {
                    continue;
                }
                if spoils(&x, &y) {
                    tile.add_present(&x, &y, factor);
                } else if is_square {
                    tile.push_square(or_zero(&x));
                } else {
                    tile.push(or_zero(&x).map(|x| x * factor), or_zero(&y));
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
        self.resize(num_groups);
        let states = states[0].as_list::<i32>();
        for (i, &group) in groups.of_each_value().iter().enumerate() {
            let state = states.value(i);
            let state = state.as_list::<i32>();
            let rows = state.len();
            if rows == 0 {
                continue;
            }
            // The rows of a tile are one after another in memory.
            let cols = elements(state, 0).len();
            let ends = state.value_offsets();
            let [from, to] = [ends[0], ends[rows]].map(i32::cast_unsigned);
            let cells = state.values().as_primitive::<Float64Type>().values();
            let cells = &cells[from as usize..to as usize];
            let is_new = self.0[group].is_none();
            let tile = self.tile(group, rows, cols)?;
            tile.make_whole();
            if is_new {
                tile.cells.copy_from_slice(cells);
            } else {
                let sums = tile.cells.iter_mut().zip(cells);
                sums.for_each(|(sum, cell)| *sum += cell);
            }
        }
        Ok(())
    }

    fn partial(&mut self, num_groups: usize) -> Vec<ArrayRef> {
        vec![self.finish(num_groups)]
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        self.resize(num_groups);
        let tiles = std::mem::take(&mut self.0);
        let size = |tile: &Option<Product>| {
            let tile = tile.as_ref();
            tile.map_or((0, 0), |tile| (tile.rows, tile.cols))
        };
        let sizes: Vec<(usize, usize)> = tiles.iter().map(size).collect();
        let count: usize = sizes.iter().map(|(rows, cols)| rows * cols).sum();
        let mut tiles = tiles.into_iter().flatten().map(Product::finish);
        // One tile stays where it is. Several are put in one buffer, so each is copied.
        let mut cells = tiles.next().unwrap_or_default();
        cells.reserve_exact(count - cells.len());
        tiles.for_each(|tile| cells.extend(tile));
        let cells = Arc::new(Float64Array::from(cells));
        lists(&HailType::Float64, &sizes, cells)
    }
}

/// The elements of list `i`.
fn elements(column: &ListArray, i: usize) -> Float64Array {
    let ends = column.value_offsets();
    let start = ends[i].cast_unsigned() as usize;
    let length = column.value_length(i).cast_unsigned() as usize;
    column
        .values()
        .as_primitive::<Float64Type>()
        .slice(start, length)
}
