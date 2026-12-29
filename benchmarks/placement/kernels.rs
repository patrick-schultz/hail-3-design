//! What the plans need and the prototype does not have. A function that both placements use takes a value on
//! each row, or a list of them, and runs the same loop.

use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, ArrowPrimitiveType, AsArray, Int32Array, Int64Array, ListArray, UInt64Array,
};
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::{DataType, Field, Int32Type, Int64Type};
use datafusion::common::Result;
use datafusion::logical_expr::{
    ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
};
use hail_core::aggregators::{
    AggError, AggProperties, AggSignature, Aggregator, GroupedState, Groups, Scalars, tile_of_first,
};
use hail_core::types::{HailType, Value};

fn list_type(ty: DataType) -> DataType {
    DataType::List(Arc::new(Field::new_list_field(ty, true)))
}

/// Lists that hold these values, with no `NA` among the lists.
fn lists(offsets: OffsetBuffer<i32>, values: ArrayRef) -> ArrayRef {
    let field = Field::new_list_field(values.data_type().clone(), true);
    Arc::new(ListArray::new(field.into(), offsets, values, None))
}

/// The values of some lists one after another, and their offsets from 0. No list is `NA`.
fn flat(column: &ArrayRef) -> (OffsetBuffer<i32>, ArrayRef) {
    let list = column.as_list::<i32>();
    let offsets = list.offsets();
    let (start, end) = (offsets[0], offsets[list.len()]);
    let values = list.values().slice(start as usize, (end - start) as usize);
    let offsets = OffsetBuffer::from_lengths(offsets.lengths());
    (offsets, values)
}

/// Which loop a [`Kernel`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Loop {
    At,
    Search,
    Covered,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Kernel {
    of: Loop,
    signature: Signature,
}

fn call(of: Loop, args: Vec<Expr>) -> Expr {
    let signature = Signature::any(args.len(), Volatility::Immutable);
    ScalarUDF::new_from_impl(Kernel { of, signature }).call(args)
}

/// The elements of a shared list of `int64` at `row - first`, for a row or for each of a list of rows.
pub fn at(shared: Expr, row: Expr, first: Expr) -> Expr {
    call(Loop::At, vec![shared, row, first])
}

/// How many elements of a shared list are before each value of a list. The values increase. It is
/// `searchsorted` for a list of values.
pub fn search(shared: Expr, value: Expr) -> Expr {
    call(Loop::Search, vec![shared, value])
}

/// `hi - lo` where `gq` is at least this, and 0 elsewhere: what `where` and `weight` give a count.
pub fn covered(lo: Expr, hi: Expr, gq: Expr, least: Expr) -> Expr {
    call(Loop::Covered, vec![lo, hi, gq, least])
}

/// The number of elements of `list` that are before each value. The values increase.
fn search_run<T: PartialOrd>(list: &[T], values: &[T], places: &mut Vec<i64>) {
    // A walk along the list looks at each element once, and a binary search at a few for each value.
    if values.len() * list.len().max(2).ilog2() as usize > 2 * list.len() {
        let mut place = 0;
        places.extend(values.iter().map(|value| {
            while place < list.len() && list[place] < *value {
                place += 1;
            }
            place as i64
        }));
    } else {
        let place = |value: &T| list.partition_point(|element| element < value) as i64;
        places.extend(values.iter().map(place));
    }
}

fn searched<T: ArrowPrimitiveType>(
    shared: &ArrayRef,
    values: &ArrayRef,
    offsets: &OffsetBuffer<i32>,
) -> ArrayRef
where
    T::Native: PartialOrd,
{
    let views = shared.as_list_view::<i32>();
    let elements = views.values().as_primitive::<T>().values();
    let values = values.as_primitive::<T>().values();
    let list = |row: usize| {
        let start = views.offsets()[row] as usize;
        &elements[start..start + views.sizes()[row] as usize]
    };
    let mut places = Vec::with_capacity(values.len());
    for (row, ends) in offsets.windows(2).enumerate() {
        let values = &values[ends[0] as usize..ends[1] as usize];
        search_run(list(row), values, &mut places);
    }
    Arc::new(Int64Array::from(places))
}

fn taken(
    shared: &ArrayRef,
    rows: &ArrayRef,
    first: &ArrayRef,
    offsets: Option<&OffsetBuffer<i32>>,
) -> ArrayRef {
    let views = shared.as_list_view::<i32>();
    let elements = views.values().as_primitive::<Int64Type>().values();
    let rows = rows.as_primitive::<Int64Type>().values();
    let first = first.as_primitive::<Int64Type>().values();
    let list = |i: usize| {
        let start = views.offsets()[i] as usize;
        &elements[start..start + views.sizes()[i] as usize]
    };
    let mut found = Vec::with_capacity(rows.len());
    match offsets {
        None => found.extend((0..rows.len()).map(|i| list(i)[(rows[i] - first[i]) as usize])),
        Some(offsets) => {
            for (i, ends) in offsets.windows(2).enumerate() {
                let (list, first) = (list(i), first[i]);
                let rows = &rows[ends[0] as usize..ends[1] as usize];
                found.extend(rows.iter().map(|row| list[(row - first) as usize]));
            }
        }
    }
    Arc::new(Int64Array::from(found))
}

fn covered_loop(lo: &ArrayRef, hi: &ArrayRef, gq: &ArrayRef, least: i32) -> ArrayRef {
    let [lo, hi, gq] = [lo, hi, gq].map(|column| column.as_primitive::<Int32Type>());
    let each = lo.values().iter().zip(hi.values()).zip(gq.values());
    let lengths = each.map(|((lo, hi), gq)| u64::from(*gq >= least) * i64::from(hi - lo) as u64);
    let lengths = UInt64Array::from_iter_values(lengths);
    let (_, lengths, _) = lengths.into_parts();
    Arc::new(UInt64Array::new(lengths, gq.nulls().cloned()))
}

impl ScalarUDFImpl for Kernel {
    fn name(&self) -> &str {
        match self.of {
            Loop::At => "at",
            Loop::Search => "search_on",
            Loop::Covered => "covered",
        }
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        let (value, result) = match self.of {
            Loop::At | Loop::Search => (&args[1], DataType::Int64),
            Loop::Covered => (&args[0], DataType::UInt64),
        };
        Ok(match value {
            DataType::List(_) => list_type(result),
            _ => result,
        })
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let columns = args.args.iter().map(|arg| arg.to_array(args.number_rows));
        let mut columns = columns.collect::<Result<Vec<_>>>()?;
        let of_lists = match self.of {
            Loop::At | Loop::Search => 1..2,
            Loop::Covered => 0..3,
        };
        let mut offsets = None;
        if matches!(columns[of_lists.start].data_type(), DataType::List(_)) {
            for column in &mut columns[of_lists] {
                let (of_column, values) = flat(column);
                offsets = Some(of_column);
                *column = values;
            }
        }
        let found = match (self.of, &columns[..]) {
            (Loop::At, [shared, rows, first]) => taken(shared, rows, first, offsets.as_ref()),
            (Loop::Search, [shared, values]) => {
                let offsets = offsets.as_ref().expect("it takes a list");
                match values.data_type() {
                    DataType::Int32 => searched::<Int32Type>(shared, values, offsets),
                    _ => searched::<Int64Type>(shared, values, offsets),
                }
            }
            (_, [lo, hi, gq, least]) => {
                covered_loop(lo, hi, gq, least.as_primitive::<Int32Type>().value(0))
            }
            _ => unreachable!("the planner counted the arguments"),
        };
        Ok(ColumnarValue::Array(match offsets {
            Some(offsets) => lists(offsets, found),
            None => found,
        }))
    }
}

const ANY: Scalars = Scalars {
    natural: false,
    boolean: false,
    integer: false,
    real: false,
};

/// `sum` for each place of a list, where an input row is a value for one place. The arguments are the
/// place and the value. In the notation it is `ac[strip][v] <- sum(…)`, over calls that are rows.
#[derive(Debug)]
pub struct Scatter(AggSignature);

impl Scatter {
    pub fn of_sum() -> Arc<dyn Aggregator> {
        let list = HailType::array(HailType::Int64);
        Arc::new(Scatter(AggSignature {
            args: vec![HailType::Int64, HailType::Int32],
            state: vec![list.clone()],
            result: list,
        }))
    }
}

impl Aggregator for Scatter {
    fn signature(&self) -> &AggSignature {
        &self.0
    }

    fn properties(&self) -> AggProperties {
        AggProperties {
            commutative: true,
            scalars: ANY,
            skips: vec![],
        }
    }

    fn state(&self) -> Box<dyn GroupedState> {
        Box::new(Sums(vec![]))
    }

    fn empty(&self) -> Value {
        Value::Array(vec![])
    }
}

struct Sums(Vec<Vec<i64>>);

impl Sums {
    fn add(sums: &mut Vec<i64>, places: &[i64], values: &[i32]) {
        for (place, value) in places.iter().zip(values) {
            let place = *place as usize;
            if place >= sums.len() {
                sums.resize(place + 1, 0);
            }
            sums[place] += i64::from(*value);
        }
    }
}

impl GroupedState for Sums {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        _: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        self.0.resize_with(num_groups.max(self.0.len()), Vec::new);
        let places = args[0].as_primitive::<Int64Type>().values();
        let values: &Int32Array = args[1].as_primitive();
        assert_eq!(values.null_count(), 0);
        let values = values.values();
        match groups {
            Groups::Runs { groups, offsets } => {
                for (group, ends) in groups.iter().zip(offsets.windows(2)) {
                    let run = ends[0] as usize..ends[1] as usize;
                    Self::add(&mut self.0[*group], &places[run.clone()], &values[run]);
                }
            }
            groups => {
                // The rows of a strip are together.
                let groups = groups.of_each_value();
                let mut start = 0;
                for run in groups.chunk_by(|a, b| a == b) {
                    let of_run = start..start + run.len();
                    start = of_run.end;
                    Self::add(
                        &mut self.0[run[0]],
                        &places[of_run.clone()],
                        &values[of_run],
                    );
                }
            }
        }
        Ok(())
    }

    fn merge(&mut self, _: &[ArrayRef], _: Groups, _: usize) -> Result<(), AggError> {
        unreachable!("a strip is in one partition")
    }

    fn partial(&mut self, _: usize) -> Vec<ArrayRef> {
        unreachable!("a strip is in one partition")
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        self.0.resize_with(num_groups, Vec::new);
        let sums = std::mem::take(&mut self.0);
        let offsets = OffsetBuffer::from_lengths(sums.iter().map(Vec::len));
        lists(offsets, Arc::new(Int64Array::from(sums.concat())))
    }

    fn split(&mut self, first: usize) -> Option<Box<dyn GroupedState>> {
        let rest = self.0.split_off(first.min(self.0.len()));
        Some(Box::new(Sums(std::mem::replace(&mut self.0, rest))))
    }
}

/// `tile(first)` where an input row has a list of stretches and values, all for one column of the tile.
/// The arguments are lists of `from`, of `to` and of values, and then `rows`, `col` and `cols`.
#[derive(Debug)]
pub struct TileOfLists {
    inner: Arc<dyn Aggregator>,
    signature: AggSignature,
}

impl TileOfLists {
    pub fn of_first(ty: &HailType) -> Arc<dyn Aggregator> {
        let inner = tile_of_first(ty).unwrap();
        let places = HailType::array(HailType::Int64);
        let one = HailType::Int64;
        let args = vec![
            places.clone(),
            places,
            HailType::array(ty.clone()),
            one.clone(),
            one.clone(),
            one,
        ];
        let signature = AggSignature {
            args,
            ..inner.signature().clone()
        };
        Arc::new(TileOfLists { inner, signature })
    }
}

impl Aggregator for TileOfLists {
    fn signature(&self) -> &AggSignature {
        &self.signature
    }

    fn properties(&self) -> AggProperties {
        self.inner.properties()
    }

    fn state(&self) -> Box<dyn GroupedState> {
        Box::new(OfLists(self.inner.state()))
    }

    fn empty(&self) -> Value {
        self.inner.empty()
    }
}

struct OfLists(Box<dyn GroupedState>);

impl GroupedState for OfLists {
    fn update(
        &mut self,
        args: &[ArrayRef],
        groups: Groups,
        weights: Option<&ArrayRef>,
        num_groups: usize,
    ) -> Result<(), AggError> {
        let (offsets, from) = flat(&args[0]);
        let ((_, to), (_, values)) = (flat(&args[1]), flat(&args[2]));
        let each = |column: &ArrayRef| -> ArrayRef {
            let column = column.as_primitive::<Int64Type>().values();
            let runs = column.iter().zip(offsets.lengths());
            let mut repeated = Vec::with_capacity(from.len());
            runs.for_each(|(value, count)| repeated.extend(std::iter::repeat_n(*value, count)));
            Arc::new(Int64Array::from(repeated))
        };
        let [rows, col, cols] = [&args[3], &args[4], &args[5]].map(each);
        let groups = Groups::Runs {
            groups: &groups.of_each_value(),
            offsets: &offsets,
        };
        let args = [from.clone(), to, rows, col, cols, values];
        self.0.update(&args, groups, weights, num_groups)
    }

    fn merge(&mut self, _: &[ArrayRef], _: Groups, _: usize) -> Result<(), AggError> {
        unreachable!("a strip is in one partition")
    }

    fn partial(&mut self, _: usize) -> Vec<ArrayRef> {
        unreachable!("a strip is in one partition")
    }

    fn finish(&mut self, num_groups: usize) -> ArrayRef {
        self.0.finish(num_groups)
    }

    fn split(&mut self, first: usize) -> Option<Box<dyn GroupedState>> {
        Some(Box::new(OfLists(self.0.split(first)?)))
    }
}
