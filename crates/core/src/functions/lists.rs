//! Functions over the lists that hold nested variables.

use std::cmp::Ordering;
use std::sync::{Arc, LazyLock};

use arrow::array::{
    Array, ArrayRef, ArrowPrimitiveType, AsArray, Float64Array, Int64Array, ListArray,
    ListViewArray, NullBufferBuilder, UInt64Array, make_comparator,
};
use arrow::buffer::OffsetBuffer;
use arrow::compute::{SortOptions, cast as cast_array, concat, take, take_arrays};
use arrow::datatypes::{DataType, Field, FieldRef, Float64Type, Int32Type, Int64Type};
use datafusion_common::{Result, ScalarValue, exec_datafusion_err, exec_err, plan_err};
use datafusion_expr::expr::{HigherOrderFunction, LambdaVariable};
use datafusion_expr::expr_fn::lambda;
use datafusion_expr::{
    ColumnarValue, Expr as DfExpr, HigherOrderFunctionArgs, HigherOrderReturnFieldArgs,
    HigherOrderSignature, HigherOrderUDF, HigherOrderUDFImpl, LambdaParametersProgress,
    ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, ValueOrLambda, Volatility, cast,
};

use crate::flat::Flat;
use crate::tiles::transpose;
use crate::types::HailType;

/// The value of `body` at each place of some lists, which have one length on each row. `body` reads
/// element `i` of the lists as `element(i, ..)`, and columns as they are. A row where a list is `NA`
/// has no list.
///
/// It is DataFusion's `array_transform` over several lists.
pub fn zip_map(lists: Vec<DfExpr>, body: DfExpr) -> DfExpr {
    let params: Vec<String> = (0..lists.len()).map(|i| format!("x{i}")).collect();
    let args = lists.into_iter().chain([lambda(params, body)]).collect();
    DfExpr::HigherOrderFunction(HigherOrderFunction::new(zip_map_udf(), args))
}

/// An element of list `i`, in the body of a [`zip_map`].
pub fn element(i: usize, ty: &DataType) -> DfExpr {
    let name = format!("x{i}");
    let field = Arc::new(Field::new(&name, ty.clone(), true));
    DfExpr::LambdaVariable(LambdaVariable::new(name, Some(field)))
}

pub(super) fn zip_map_udf() -> Arc<HigherOrderUDF> {
    static ZIP_MAP: LazyLock<Arc<HigherOrderUDF>> = LazyLock::new(|| {
        Arc::new(HigherOrderUDF::new_from_impl(ZipMap {
            signature: HigherOrderSignature::variadic_any(Volatility::Immutable),
        }))
    });
    Arc::clone(&ZIP_MAP)
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct ZipMap {
    signature: HigherOrderSignature,
}

fn element_field(list: &FieldRef) -> Result<FieldRef> {
    match list.data_type() {
        DataType::List(element) => Ok(Arc::clone(element)),
        other => plan_err!("zip_map takes lists, and got {other}"),
    }
}

impl HigherOrderUDFImpl for ZipMap {
    fn name(&self) -> &'static str {
        "zip_map"
    }

    fn signature(&self) -> &HigherOrderSignature {
        &self.signature
    }

    fn lambda_parameters(
        &self,
        _: usize,
        fields: &[ValueOrLambda<FieldRef, Option<FieldRef>>],
    ) -> Result<LambdaParametersProgress> {
        let elements = fields
            .iter()
            .filter_map(|field| match field {
                ValueOrLambda::Value(list) => Some(element_field(list)),
                ValueOrLambda::Lambda(_) => None,
            })
            .collect::<Result<_>>()?;
        Ok(LambdaParametersProgress::Complete(vec![elements]))
    }

    fn return_field_from_args(&self, args: HigherOrderReturnFieldArgs) -> Result<FieldRef> {
        let Some(ValueOrLambda::Lambda(body)) = args.arg_fields.last() else {
            return plan_err!("the last argument of zip_map is its body");
        };
        let element = Arc::new(Field::new_list_field(body.data_type().clone(), true));
        Ok(Arc::new(Field::new("", DataType::List(element), true)))
    }

    fn invoke_with_args(&self, args: HigherOrderFunctionArgs) -> Result<ColumnarValue> {
        let Some((ValueOrLambda::Lambda(body), lists)) = args.args.split_last() else {
            return exec_err!("the last argument of zip_map is its body");
        };
        let lists = lists
            .iter()
            .map(|list| match list {
                ValueOrLambda::Value(list) => list.to_array(args.number_rows),
                ValueOrLambda::Lambda(_) => exec_err!("zip_map has one body"),
            })
            .collect::<Result<Vec<_>>>()?;
        let lists = Flat::new(&lists).map_err(|error| exec_datafusion_err!("{error}"))?;
        let elements: Vec<_> = lists
            .elements
            .iter()
            .map(|array| || Ok(Arc::clone(array)))
            .collect();
        let elements: Vec<&dyn Fn() -> Result<ArrayRef>> =
            elements.iter().map(|array| array as _).collect();
        let values = body
            .evaluate(&elements, |columns| {
                Ok(take_arrays(columns, &rows(&lists.offsets), None)?)
            })?
            .into_array(lists.offsets.last().cast_unsigned() as usize)?;
        let element = Arc::new(Field::new_list_field(values.data_type().clone(), true));
        let list = ListArray::try_new(element, lists.offsets, values, lists.nulls)?;
        Ok(ColumnarValue::Array(Arc::new(list)))
    }
}

/// The row of each element.
fn rows(offsets: &OffsetBuffer<i32>) -> UInt64Array {
    let rows = offsets.lengths().enumerate();
    UInt64Array::from_iter_values(
        rows.flat_map(|(row, length)| std::iter::repeat_n(row as u64, length)),
    )
}

/// The elements of a list at some places, which are a list of int64 that count from 0. An `NA` place
/// gives an `NA` element. The list can be a [`shared`] one.
pub fn take_places(list: DfExpr, places: DfExpr) -> DfExpr {
    take_places_udf().call(vec![list, places])
}

pub(super) fn take_places_udf() -> Arc<ScalarUDF> {
    static TAKE: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
        Arc::new(ScalarUDF::new_from_impl(TakePlaces {
            signature: Signature::any(2, Volatility::Immutable),
        }))
    });
    Arc::clone(&TAKE)
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct TakePlaces {
    signature: Signature,
}

impl ScalarUDFImpl for TakePlaces {
    fn name(&self) -> &'static str {
        "take_places"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        Ok(match &args[0] {
            DataType::ListView(element) => DataType::List(Arc::clone(element)),
            list => list.clone(),
        })
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let (rows, is_constant) = rows_of(&args);
        let list = Lists::new(&args.args[0])?;
        let (DataType::List(element) | DataType::ListView(element)) = list.lists.data_type() else {
            return exec_err!("take_places takes a list");
        };
        let list_at = list.places();
        // One list of places for every row is the usual case.
        let one = match &args.args[1] {
            ColumnarValue::Scalar(places) => Some(places.to_array()?),
            ColumnarValue::Array(_) => None,
        };
        let each = match &args.args[1] {
            ColumnarValue::Scalar(_) => None,
            ColumnarValue::Array(places) => Some(places.as_list::<i32>()),
        };
        let one = one.as_ref().map(|places| places.as_list::<i32>());
        let mut indices: Vec<u64> = Vec::new();
        let mut known = NullBufferBuilder::new(0);
        let mut lengths = Vec::with_capacity(rows);
        let mut nulls = Vec::with_capacity(rows);
        for row in 0..rows {
            let (places, at) = match (one, each) {
                (Some(places), _) => (places, 0),
                (_, Some(places)) => (places, row),
                (None, None) => return exec_err!("take_places has two arguments"),
            };
            let found = list_at(row).filter(|_| places.is_valid(at));
            nulls.push(found.is_some());
            let Some((start, length)) = found else {
                lengths.push(0);
                continue;
            };
            let [start, length] = [start, length].map(|of| (of as u64).cast_signed());
            let places = places.value(at);
            let places = places.as_primitive::<Int64Type>();
            lengths.push(places.len());
            if places.null_count() == 0 {
                // Without a branch for each place, so that these are vector loops.
                let places = places.values().iter();
                let inside = |all, &place| all & (0..length).contains(&place);
                if !places.clone().fold(true, inside) {
                    return exec_err!("a place outside a list of {length}");
                }
                known.append_n_non_nulls(places.len());
                indices.extend(places.map(|place| (start + place).cast_unsigned()));
                continue;
            }
            for place in places {
                if place.is_some_and(|place| !(0..length).contains(&place)) {
                    return exec_err!("a place outside a list of {length}");
                }
                known.append(place.is_some());
                indices.push(place.map_or(0, |place| (start + place).cast_unsigned()));
            }
        }
        let indices = UInt64Array::new(indices.into(), known.finish());
        let values = take(list.elements(), &indices, None)?;
        let taken = ListArray::try_new(
            Arc::clone(element),
            OffsetBuffer::from_lengths(lengths),
            values,
            Some(nulls.into()),
        )?;
        returned(Arc::new(taken), is_constant)
    }
}

/// How many rows to compute, and whether that is one row for all because every argument is a constant.
fn rows_of(args: &ScalarFunctionArgs) -> (usize, bool) {
    let mut each = args.args.iter();
    match each.all(|arg| matches!(arg, ColumnarValue::Scalar(_))) {
        true => (1, true),
        false => (args.number_rows, false),
    }
}

fn returned(values: ArrayRef, is_constant: bool) -> Result<ColumnarValue> {
    Ok(if is_constant {
        ColumnarValue::Scalar(ScalarValue::try_from_array(&values, 0)?)
    } else {
        ColumnarValue::Array(values)
    })
}

/// Lists on the rows, or one list for all of them, which is not copied.
pub(super) struct Lists {
    lists: ArrayRef,
    is_one: bool,
}

impl Lists {
    pub(super) fn new(arg: &ColumnarValue) -> Result<Lists> {
        Ok(match arg {
            ColumnarValue::Scalar(list) => Lists {
                lists: list.to_array()?,
                is_one: true,
            },
            ColumnarValue::Array(lists) => Lists {
                lists: Arc::clone(lists),
                is_one: false,
            },
        })
    }

    pub(super) fn elements(&self) -> &ArrayRef {
        match self.lists.as_list_view_opt::<i32>() {
            Some(views) => views.values(),
            None => self.lists.as_list::<i32>().values(),
        }
    }

    /// Where the list of a row starts in the elements, and its length. `None` if it is `NA`.
    pub(super) fn places(&self) -> impl Fn(usize) -> Option<(usize, usize)> + '_ {
        let (starts, lengths) = match self.lists.as_list_view_opt::<i32>() {
            Some(views) => (&views.offsets()[..], Some(&views.sizes()[..])),
            None => (self.lists.as_list::<i32>().value_offsets(), None),
        };
        let nulls = self.lists.nulls();
        let place = |of: i32| of.cast_unsigned() as usize;
        move |row| {
            let row = if self.is_one { 0 } else { row };
            let start = starts[row];
            let length = lengths.map_or_else(|| starts[row + 1] - start, |lengths| lengths[row]);
            let is_valid = nulls.is_none_or(|nulls| nulls.is_valid(row));
            is_valid.then(|| (place(start), place(length)))
        }
    }
}

/// The element of a list at a place, which is an int64 that counts from 0. It is `NA` at an `NA`
/// place.
///
/// DataFusion's `array_element` copies a list that is the same for every row to each of them.
pub fn take_place(list: DfExpr, place: DfExpr) -> DfExpr {
    take_place_udf().call(vec![list, place])
}

pub(super) fn take_place_udf() -> Arc<ScalarUDF> {
    static TAKE: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
        Arc::new(ScalarUDF::new_from_impl(TakePlace {
            signature: Signature::any(2, Volatility::Immutable),
        }))
    });
    Arc::clone(&TAKE)
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct TakePlace {
    signature: Signature,
}

impl ScalarUDFImpl for TakePlace {
    fn name(&self) -> &'static str {
        "take_place"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        match &args[0] {
            DataType::List(element) => Ok(element.data_type().clone()),
            other => plan_err!("take_place takes a list, and got {other}"),
        }
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let (rows, is_constant) = rows_of(&args);
        let lists = Lists::new(&args.args[0])?;
        let places = args.args[1].to_array(rows)?;
        let places = places.as_primitive::<Int64Type>();
        let mut indices = Vec::with_capacity(rows);
        let at = lists.places();
        for (row, place) in places.iter().enumerate() {
            let (Some((start, length)), Some(place)) = (at(row), place) else {
                indices.push(None);
                continue;
            };
            let inside = usize::try_from(place).ok().filter(|place| *place < length);
            let Some(place) = inside else {
                return exec_err!("place {place} in a list of {length}");
            };
            indices.push(Some((start + place) as u64));
        }
        returned(
            take(lists.elements(), &UInt64Array::from(indices), None)?,
            is_constant,
        )
    }
}

/// Lists that a join gives to many rows without copying them: each row holds where its list is.
/// [`search`] and [`searchsorted`] take them as they take other lists.
pub fn shared(list: DfExpr, element: &DataType) -> DfExpr {
    let element = Arc::new(Field::new_list_field(element.clone(), true));
    cast(list, DataType::ListView(element))
}

/// Lists that hold their elements, from [`shared`] ones. If the elements are in the order of the rows
/// already, they are not copied.
pub fn unshared(list: DfExpr) -> DfExpr {
    unshared_udf().call(vec![list])
}

pub(super) fn unshared_udf() -> Arc<ScalarUDF> {
    static UNSHARED: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
        Arc::new(ScalarUDF::new_from_impl(Unshared {
            signature: Signature::any(1, Volatility::Immutable),
        }))
    });
    Arc::clone(&UNSHARED)
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Unshared {
    signature: Signature,
}

impl ScalarUDFImpl for Unshared {
    fn name(&self) -> &'static str {
        "unshared"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        match &args[0] {
            DataType::ListView(element) => Ok(DataType::List(Arc::clone(element))),
            other => plan_err!("unshared takes a list view, and got {other}"),
        }
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let (rows, is_constant) = rows_of(&args);
        let views = args.args[0].to_array(rows)?;
        let list = in_order(views.as_list_view::<i32>());
        let list = list.map_or_else(|| cast_array(&views, args.return_type()), Ok)?;
        returned(list, is_constant)
    }
}

/// The lists as they are, if each starts where the one before it ends.
fn in_order(views: &ListViewArray) -> Option<ArrayRef> {
    let mut next = views.offsets().first().copied().unwrap_or(0);
    let mut offsets = Vec::with_capacity(views.len() + 1);
    offsets.push(next);
    for (start, length) in views.offsets().iter().zip(views.sizes()) {
        if *start != next {
            return None;
        }
        next += length;
        offsets.push(next);
    }
    let DataType::ListView(element) = views.data_type() else {
        return None;
    };
    let list = ListArray::try_new(
        Arc::clone(element),
        OffsetBuffer::new(offsets.into()),
        Arc::clone(views.values()),
        views.nulls().cloned(),
    );
    Some(Arc::new(list.ok()?))
}

/// A tile with this many rows and columns that hold `value`, unless it has rows. An aggregate that no row
/// reached does not know how large its tile is.
pub fn tile_or(tile: DfExpr, rows: DfExpr, cols: DfExpr, value: DfExpr) -> DfExpr {
    tile_or_udf().call(vec![tile, rows, cols, value])
}

pub(super) fn tile_or_udf() -> Arc<ScalarUDF> {
    static TILE_OR: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
        Arc::new(ScalarUDF::new_from_impl(TileOr {
            signature: Signature::any(4, Volatility::Immutable),
        }))
    });
    Arc::clone(&TILE_OR)
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct TileOr {
    signature: Signature,
}

impl ScalarUDFImpl for TileOr {
    fn name(&self) -> &'static str {
        "tile_or"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        Ok(args[0].clone())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let (count, is_constant) = rows_of(&args);
        let tiles = args.args[0].to_array(count)?;
        // Most often there is one tile, and it is large.
        if tiles.null_count() == 0 && (0..count).all(|i| tiles.as_list::<i32>().value_length(i) > 0)
        {
            return returned(tiles, is_constant);
        }
        let mut tile_of = Vec::with_capacity(count);
        for i in 0..count {
            let tile = tiles.slice(i, 1);
            if tile.is_valid(0) && tile.as_list::<i32>().value_length(0) > 0 {
                tile_of.push(tile);
                continue;
            }
            let [rows, cols] = [1, 2].map(|arg| length_at(&args.args[arg], i));
            let (rows, cols) = (rows?, cols?);
            let value = ScalarValue::try_from_array(&args.args[3].to_array(count)?, i)?;
            let values = value.to_array_of_size(rows * cols)?;
            tile_of.push(tile_with(args.return_type(), values, rows, cols)?);
        }
        let tiles: Vec<&dyn Array> = tile_of.iter().map(AsRef::as_ref).collect();
        returned(concat(&tiles)?, is_constant)
    }
}

/// A tile with its rows and columns exchanged. One with no rows does not say how many columns it has, and
/// stays empty.
pub fn transposed(tile: DfExpr) -> DfExpr {
    transposed_udf().call(vec![tile])
}

pub(super) fn transposed_udf() -> Arc<ScalarUDF> {
    static TRANSPOSED: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
        Arc::new(ScalarUDF::new_from_impl(Transposed {
            signature: Signature::any(1, Volatility::Immutable),
        }))
    });
    Arc::clone(&TRANSPOSED)
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Transposed {
    signature: Signature,
}

impl ScalarUDFImpl for Transposed {
    fn name(&self) -> &'static str {
        "transposed"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        Ok(args[0].clone())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let (count, is_constant) = rows_of(&args);
        let tiles = args.args[0].to_array(count)?;
        let turned = (0..count).map(|i| {
            let tile = tiles.slice(i, 1);
            let Some(lists) = tile.is_valid(0).then(|| tile.as_list::<i32>().value(0)) else {
                return Ok(tile);
            };
            let lists = lists.as_list::<i32>();
            let (rows, first) = (lists.len(), lists.value_offsets()[0]);
            let cols = if rows == 0 { 0 } else { lists.value_length(0) };
            if lists.null_count() > 0 || !(0..rows).all(|row| lists.value_length(row) == cols) {
                return exec_err!("the rows of a tile are not of one length");
            }
            let (first, cols) = (
                first.cast_unsigned() as usize,
                cols.cast_unsigned() as usize,
            );
            let cells = lists.values().slice(first, rows * cols);
            let values = match cells.as_primitive_opt::<Float64Type>() {
                Some(numbers) if numbers.null_count() == 0 => {
                    Arc::new(Float64Array::from(transpose(numbers.values(), cols)))
                }
                _ => {
                    let places = (0..cols).flat_map(|col| (0..rows).map(move |row| (row, col)));
                    let places = places.map(|(row, col)| (row * cols + col) as u64);
                    take(&cells, &UInt64Array::from_iter_values(places), None)?
                }
            };
            tile_with(args.return_type(), values, cols, rows)
        });
        let turned = turned.collect::<Result<Vec<ArrayRef>>>()?;
        match &turned[..] {
            [] => returned(tiles, is_constant),
            [only] => returned(Arc::clone(only), is_constant),
            _ => {
                let turned: Vec<&dyn Array> = turned.iter().map(AsRef::as_ref).collect();
                returned(concat(&turned)?, is_constant)
            }
        }
    }
}

/// A row of a column of lengths.
fn length_at(lengths: &ColumnarValue, row: usize) -> Result<usize> {
    let lengths = match lengths {
        ColumnarValue::Scalar(length) => length.to_array()?,
        ColumnarValue::Array(lengths) => lengths.slice(row, 1),
    };
    let lengths = cast_array(&lengths, &DataType::Int64)?;
    let length = lengths.as_primitive::<Int64Type>().value(0);
    usize::try_from(length)
        .map_err(|_| exec_datafusion_err!("a tile with {length} rows or columns"))
}

/// One tile with these values, row by row.
fn tile_with(ty: &DataType, values: ArrayRef, rows: usize, cols: usize) -> Result<ArrayRef> {
    let DataType::List(row) = ty else {
        return plan_err!("a tile is a list of lists, and not {ty}");
    };
    let DataType::List(element) = row.data_type() else {
        return plan_err!("a tile is a list of lists, and not {ty}");
    };
    let lengths = OffsetBuffer::from_lengths(std::iter::repeat_n(cols, rows));
    let lists = ListArray::try_new(Arc::clone(element), lengths, values, None)?;
    let whole = OffsetBuffer::from_lengths([rows]);
    Ok(Arc::new(ListArray::try_new(
        Arc::clone(row),
        whole,
        Arc::new(lists),
        None,
    )?))
}

/// The place of some values in the lists of a key, which are sorted by it with `NA` last. There is a
/// list for each part of the key, and a value. It is `NA` if the key does not have them, or if one is
/// `NA`.
pub fn search(keys: Vec<DfExpr>, values: Vec<DfExpr>) -> DfExpr {
    search_udf().call(keys.into_iter().chain(values).collect())
}

/// How many places of the lists of a key are before some values. It takes what [`search`] does, but a key
/// can repeat. It is `NA` if a value is.
///
/// Where the key has one part, there can be a list of values on each row. The result is then a list too, and
/// has none where there is no list of values. If the values rise, as the places of the calls of a sample do,
/// the two lists are gone through together.
pub fn searchsorted(keys: Vec<DfExpr>, values: Vec<DfExpr>) -> DfExpr {
    searchsorted_udf().call(keys.into_iter().chain(values).collect())
}

pub(super) fn search_udf() -> Arc<ScalarUDF> {
    static SEARCH: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| Search::udf("search"));
    Arc::clone(&SEARCH)
}

pub(super) fn searchsorted_udf() -> Arc<ScalarUDF> {
    static SEARCHSORTED: LazyLock<Arc<ScalarUDF>> =
        LazyLock::new(|| Search::udf(SEARCHSORTED_NAME));
    Arc::clone(&SEARCHSORTED)
}

const SEARCHSORTED_NAME: &str = "searchsorted";

/// How many elements of a list are before each value.
fn count_run<T: Copy + PartialOrd>(list: &[T], values: &[T], places: &mut Vec<i64>) {
    let search = |value: &T| list.partition_point(|element| element < value);
    // Going along the list looks at each element once, and a search at a few for each value.
    let steps = list.len().max(2).ilog2() as usize;
    if values.len() * steps <= 2 * list.len() {
        places.extend(values.iter().map(|value| search(value) as i64));
        return;
    }
    let (mut place, mut before) = (0, None);
    places.extend(values.iter().map(|value| {
        if before.is_some_and(|before| *value < before) {
            place = search(value);
        }
        before = Some(*value);
        while place < list.len() && list[place] < *value {
            place += 1;
        }
        place as i64
    }));
}

/// [`searchsorted`] for lists of values, where no element is `NA`.
fn count_runs<T: ArrowPrimitiveType>(key: &Lists, values: &Flat) -> Option<Vec<i64>>
where
    T::Native: PartialOrd,
{
    let elements = key.elements().as_primitive_opt::<T>()?;
    let asked = values.elements[0].as_primitive_opt::<T>()?;
    if elements.null_count() + asked.null_count() > 0 {
        return None;
    }
    let at = key.places();
    let mut places = Vec::with_capacity(asked.len());
    for (row, ends) in values.offsets.windows(2).enumerate() {
        let asked =
            &asked.values()[ends[0].cast_unsigned() as usize..ends[1].cast_unsigned() as usize];
        if !asked.is_empty() {
            let (start, length) = at(row)?;
            count_run(
                &elements.values()[start..start + length],
                asked,
                &mut places,
            );
        }
    }
    Some(places)
}

/// Where some values are in a list that rises, with none of either `NA`. There is a list of values on each row,
/// and a value that is not there has no place. If the list has every number between its ends, as the rows of a
/// strip do that no filter dropped one of, that is a subtraction.
pub fn places_of(list: DfExpr, values: DfExpr) -> DfExpr {
    places_of_udf().call(vec![list, values])
}

pub(super) fn places_of_udf() -> Arc<ScalarUDF> {
    static PLACES_OF: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
        Arc::new(ScalarUDF::new_from_impl(PlacesOf {
            signature: Signature::any(2, Volatility::Immutable),
        }))
    });
    Arc::clone(&PLACES_OF)
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct PlacesOf {
    signature: Signature,
}

impl ScalarUDFImpl for PlacesOf {
    fn name(&self) -> &'static str {
        "places_of"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(HailType::array(HailType::Int64).arrow())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let lists = Lists::new(&args.args[0])?;
        let values = args.args[1].to_array(args.number_rows)?;
        let values = Flat::new([&values]).map_err(|error| exec_datafusion_err!("{error}"))?;
        let elements = lists.elements().as_primitive::<Int64Type>();
        let asked = values.elements[0].as_primitive::<Int64Type>();
        if elements.null_count() + asked.null_count() > 0 {
            return exec_err!("places_of takes no NA");
        }
        let at = lists.places();
        let mut places: Vec<i64> = Vec::with_capacity(asked.len());
        let mut known = NullBufferBuilder::new(asked.len());
        for (row, ends) in values.offsets.windows(2).enumerate() {
            let [from, to] = [ends[0], ends[1]].map(|end| end.cast_unsigned() as usize);
            let asked = &asked.values()[from..to];
            let (start, length) = at(row).unwrap_or((0, 0));
            let list = &elements.values()[start..start + length];
            let ([first, ..], [.., last]) = (list, list) else {
                places.resize(to, 0);
                known.append_n_nulls(asked.len());
                continue;
            };
            let count = length as u64;
            if last.wrapping_sub(*first).cast_unsigned() == count - 1 {
                let place = |value: &i64| value.wrapping_sub(*first);
                places.extend(asked.iter().map(place));
                let is_there = |place: &i64| place.cast_unsigned() < count;
                if places[from..]
                    .iter()
                    .fold(true, |all, place| all & is_there(place))
                {
                    known.append_n_non_nulls(asked.len());
                } else {
                    places[from..]
                        .iter()
                        .for_each(|place| known.append(is_there(place)));
                }
                continue;
            }
            count_run(list, asked, &mut places);
            for (place, value) in places[from..].iter().zip(asked) {
                known.append(list.get(place.cast_unsigned() as usize) == Some(value));
            }
        }
        let field = Arc::new(Field::new_list_field(DataType::Int64, true));
        let places = Int64Array::new(places.into(), known.finish());
        let places = ListArray::try_new(field, values.offsets, Arc::new(places), values.nulls)?;
        Ok(ColumnarValue::Array(Arc::new(places)))
    }
}

/// Both functions, which are told apart by their names.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Search {
    name: &'static str,
    signature: Signature,
}

impl Search {
    fn udf(name: &'static str) -> Arc<ScalarUDF> {
        Arc::new(ScalarUDF::new_from_impl(Search {
            name,
            signature: Signature::variadic_any(Volatility::Immutable),
        }))
    }
}

/// `searchsorted` in lists of one number with no `NA`, such as the loci of a strip. A comparator costs
/// more than the rest of the search.
fn count_before<T: ArrowPrimitiveType>(key: &Lists, values: &ArrayRef) -> Option<Int64Array> {
    let elements = key.elements().as_primitive_opt::<T>()?;
    if elements.null_count() > 0 {
        return None;
    }
    let values = values.as_primitive::<T>();
    let mut places = Vec::with_capacity(values.len());
    let mut nulls = NullBufferBuilder::new(values.len());
    let at = key.places();
    for (row, value) in values.values().iter().enumerate() {
        let Some((start, length)) = at(row).filter(|_| values.is_valid(row)) else {
            places.push(0);
            nulls.append_null();
            continue;
        };
        let list = &elements.values()[start..start + length];
        let place = list.partition_point(|element| element < value);
        places.push(i64::try_from(place).ok()?);
        nulls.append_non_null();
    }
    Some(Int64Array::new(places.into(), nulls.finish()))
}

impl ScalarUDFImpl for Search {
    fn name(&self) -> &'static str {
        self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        let (keys, values) = args.split_at(args.len() / 2);
        let has = |(key, value): (&DataType, &DataType)| match key {
            DataType::List(element) | DataType::ListView(element) => element.data_type() == value,
            _ => false,
        };
        let name = self.name;
        if let ([key], [DataType::List(value)]) = (keys, values)
            && name == SEARCHSORTED_NAME
            && has((key, value.data_type()))
        {
            return Ok(HailType::array(HailType::Int64).arrow());
        }
        if keys.is_empty() || keys.len() != values.len() || !keys.iter().zip(values).all(has) {
            return plan_err!("{name} takes a list and a value for each part of a key");
        }
        Ok(DataType::Int64)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let (rows, is_constant) = rows_of(&args);
        let (keys, values) = args.args.split_at(args.args.len() / 2);
        let keys = keys.iter().map(Lists::new).collect::<Result<Vec<_>>>()?;
        let values = values.iter().map(|value| value.to_array(rows));
        let values = values.collect::<Result<Vec<_>>>()?;
        let places: ArrayRef = match (&keys[..], &values[..]) {
            ([key], [lists]) if key.elements().data_type() != lists.data_type() => {
                self.of_lists(key, lists)?
            }
            _ => Arc::new(self.places(&keys, &values, rows)?),
        };
        returned(places, is_constant)
    }
}

impl Search {
    /// The places of a value on each row.
    fn places(&self, keys: &[Lists], values: &[ArrayRef], rows: usize) -> Result<Int64Array> {
        let order = SortOptions {
            descending: false,
            nulls_first: false,
        };
        let counts = self.name == SEARCHSORTED_NAME;
        if counts
            && let ([key], [values]) = (keys, values)
            && let Some(places) = count_before::<Int32Type>(key, values)
                .or_else(|| count_before::<Int64Type>(key, values))
        {
            return Ok(places);
        }
        let mut parts = Vec::with_capacity(keys.len());
        for (key, values) in keys.iter().zip(values) {
            let compare = make_comparator(key.elements(), values, order)?;
            parts.push((key.places(), values, compare));
        }
        let place = |row: usize| -> Result<Option<i64>> {
            let mut starts = Vec::with_capacity(parts.len());
            let mut length = None;
            for (at, values, _) in &parts {
                let (Some((start, count)), true) = (at(row), values.is_valid(row)) else {
                    return Ok(None);
                };
                if *length.get_or_insert(count) != count {
                    return exec_err!("the lists of a key have different lengths");
                }
                starts.push(start);
            }
            let compare = |place: usize| {
                let mut each = parts.iter().zip(&starts);
                let differs = each.find_map(|((_, _, compare), start)| {
                    Some(compare(start + place, row)).filter(|order| order.is_ne())
                });
                differs.unwrap_or(Ordering::Equal)
            };
            let (mut low, mut high) = (0, length.unwrap_or(0));
            while low < high {
                let middle = usize::midpoint(low, high);
                match compare(middle) {
                    Ordering::Less => low = middle + 1,
                    Ordering::Equal if !counts => return Ok(i64::try_from(middle).ok()),
                    Ordering::Equal | Ordering::Greater => high = middle,
                }
            }
            Ok(i64::try_from(low).ok().filter(|_| counts))
        };
        (0..rows).map(place).collect()
    }

    /// The places of a list of values on each row, as a list.
    fn of_lists(&self, key: &Lists, lists: &ArrayRef) -> Result<ArrayRef> {
        let values = Flat::new([lists]).map_err(|error| exec_datafusion_err!("{error}"))?;
        let places = count_runs::<Int32Type>(key, &values)
            .or_else(|| count_runs::<Int64Type>(key, &values))
            .map(Int64Array::from);
        let places = match places {
            Some(places) => places,
            // As a row for each value, which has the list of its row.
            None => {
                let keys = match key.is_one {
                    true => Arc::clone(&key.lists),
                    false => take(&key.lists, &rows(&values.offsets), None)?,
                };
                let keys = Lists {
                    lists: keys,
                    is_one: key.is_one,
                };
                let count = values.elements[0].len();
                self.places(&[keys], &values.elements, count)?
            }
        };
        let field = Arc::new(Field::new_list_field(DataType::Int64, true));
        let lists = ListArray::try_new(field, values.offsets, Arc::new(places), values.nulls)?;
        Ok(Arc::new(lists))
    }
}
