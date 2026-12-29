//! Functions over runs: stretches of the genome, held as a list of where each starts and a list of where each ends.
//! The runs of one row are in order, and no two overlap. A start is inside its run, and an end is not.

use std::sync::{Arc, LazyLock};

use arrow::array::{Array, ArrayRef, AsArray, Int32Array, Int64Array, ListArray, StructArray};
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::{DataType, Field, Fields, Int32Type};
use datafusion_common::{Result, ScalarValue, exec_err, plan_err};
use datafusion_expr::{
    ColumnarValue, Expr as DfExpr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature,
    Volatility,
};
use datafusion_functions::core::expr_fn::get_field;

use super::lists::Lists;

/// What [`runs_of`] gives.
pub const RUNS_OF: [&str; 3] = ["lo", "hi", "place"];
/// What [`intersect`] gives.
pub const INTERSECT: [&str; 4] = ["lo", "hi", "place", "other"];

/// One of the lists that these functions give together.
pub fn part(of: DfExpr, name: &str) -> DfExpr {
    get_field(of, name)
}

/// The intervals that have a point, as runs, with the place that each has in the lists. The intervals are sorted by
/// where they start, with `NA` last. It is an error if two of them overlap.
pub fn runs_of(starts: DfExpr, ends: DfExpr) -> DfExpr {
    runs_of_udf().call(vec![starts, ends])
}

/// Where runs meet other runs: a run for each pair that has a point in common, with the place of each of the two. The
/// result is in order too.
///
/// Both lists are gone through once. If the others are one list for all rows, such as the exons of the genome next to
/// the blocks of a strip, each row starts with the first that can meet its own.
pub fn intersect(runs: [DfExpr; 2], others: [DfExpr; 2]) -> DfExpr {
    intersect_udf().call(runs.into_iter().chain(others).collect())
}

pub(super) fn runs_of_udf() -> Arc<ScalarUDF> {
    static RUNS_OF: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
        Arc::new(ScalarUDF::new_from_impl(RunsOf {
            signature: Signature::any(2, Volatility::Immutable),
        }))
    });
    Arc::clone(&RUNS_OF)
}

pub(super) fn intersect_udf() -> Arc<ScalarUDF> {
    static INTERSECT: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
        Arc::new(ScalarUDF::new_from_impl(Intersect {
            signature: Signature::any(4, Volatility::Immutable),
        }))
    });
    Arc::clone(&INTERSECT)
}

/// A struct of lists: the first two of int32, and the others of int64.
fn type_of(names: &[&str]) -> DataType {
    let fields = names.iter().enumerate().map(|(i, name)| {
        let ty = if i < 2 {
            DataType::Int32
        } else {
            DataType::Int64
        };
        Field::new(*name, DataType::new_list(ty, true), true)
    });
    DataType::Struct(fields.collect())
}

/// These lists, which have the same lengths on each row, as [`type_of`] says.
fn together(
    names: &[&str],
    lengths: Vec<usize>,
    ends: [Vec<i32>; 2],
    places: impl IntoIterator<Item = Vec<i64>>,
) -> Result<ArrayRef> {
    let DataType::Struct(fields) = type_of(names) else {
        unreachable!("it is a struct")
    };
    let offsets = OffsetBuffer::from_lengths(lengths);
    let ends = ends.map(|ends| Arc::new(Int32Array::from(ends)) as ArrayRef);
    let places = places.into_iter();
    let places = places.map(|places| Arc::new(Int64Array::from(places)) as ArrayRef);
    let lists = ends.into_iter().chain(places).map(|values| {
        let element = Arc::new(Field::new_list_field(values.data_type().clone(), true));
        let list = ListArray::try_new(element, offsets.clone(), values, None)?;
        Ok(Arc::new(list) as ArrayRef)
    });
    let lists = lists.collect::<Result<Vec<_>>>()?;
    Ok(Arc::new(StructArray::try_new(
        Fields::clone(&fields),
        lists,
        None,
    )?))
}

fn are_ends(args: &[DataType]) -> bool {
    let is_list = |ty: &DataType| match ty {
        DataType::List(element) | DataType::ListView(element) => {
            *element.data_type() == DataType::Int32
        }
        _ => false,
    };
    args.iter().all(is_list)
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct RunsOf {
    signature: Signature,
}

impl ScalarUDFImpl for RunsOf {
    fn name(&self) -> &'static str {
        "runs_of"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        match are_ends(args) {
            true => Ok(type_of(&RUNS_OF)),
            false => plan_err!("runs_of takes two lists of int32, and got {args:?}"),
        }
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let mut lengths = Vec::with_capacity(args.number_rows);
        let mut ends = [vec![], vec![]];
        let mut places = Vec::new();
        let [starts, stops] = [0, 1].map(|i| args.args[i].to_array(args.number_rows));
        let (starts, stops) = (starts?, stops?);
        let (starts, stops) = (starts.as_list::<i32>(), stops.as_list::<i32>());
        for row in 0..args.number_rows {
            let before = places.len();
            if starts.is_valid(row) && stops.is_valid(row) {
                let (starts, stops) = (starts.value(row), stops.value(row));
                let starts = starts.as_primitive::<Int32Type>();
                let stops = stops.as_primitive::<Int32Type>();
                if starts.len() != stops.len() {
                    return exec_err!("runs_of takes two lists of one length");
                }
                let mut last: Option<(i32, i32)> = None;
                for (place, interval) in starts.iter().zip(stops).enumerate() {
                    let (Some(start), Some(end)) = interval else {
                        continue;
                    };
                    if start >= end {
                        continue;
                    }
                    if let Some((from, to)) = last.filter(|(_, to)| start < *to) {
                        return exec_err!(
                            "the intervals [{from}, {to}) and [{start}, {end}) overlap"
                        );
                    }
                    last = Some((start, end));
                    ends[0].push(start);
                    ends[1].push(end);
                    places.push(place as i64);
                }
            }
            lengths.push(places.len() - before);
        }
        let runs = together(&RUNS_OF, lengths, ends, [places])?;
        Ok(ColumnarValue::Array(runs))
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Intersect {
    signature: Signature,
}

/// The runs of each row.
struct Runs {
    ends: [Lists; 2],
}

impl Runs {
    fn new(ends: &[ColumnarValue]) -> Result<Runs> {
        let runs = Runs {
            ends: [Lists::new(&ends[0])?, Lists::new(&ends[1])?],
        };
        if runs.ends.iter().any(|end| end.elements().null_count() > 0) {
            return exec_err!("intersect takes no NA");
        }
        Ok(runs)
    }

    fn at<'a>(&'a self) -> impl Fn(usize) -> Result<[&'a [i32]; 2]> + 'a {
        let of = self.ends.each_ref().map(|end| {
            let values = end.elements().as_primitive::<Int32Type>().values();
            (end.places(), &values[..])
        });
        move |row| {
            let [los, his] = of.each_ref().map(|(places, values)| {
                let (start, length) = places(row).unwrap_or((0, 0));
                &values[start..start + length]
            });
            match los.len() == his.len() {
                true => Ok([los, his]),
                false => exec_err!("runs with {} starts and {} ends", los.len(), his.len()),
            }
        }
    }
}

impl ScalarUDFImpl for Intersect {
    fn name(&self) -> &'static str {
        "intersect"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        match are_ends(args) {
            true => Ok(type_of(&INTERSECT)),
            false => plan_err!("intersect takes four lists of int32, and got {args:?}"),
        }
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let is_constant = args
            .args
            .iter()
            .all(|arg| matches!(arg, ColumnarValue::Scalar(_)));
        let rows = if is_constant { 1 } else { args.number_rows };
        let (one, other) = (Runs::new(&args.args[..2])?, Runs::new(&args.args[2..])?);
        let (one, other) = (one.at(), other.at());
        let mut lengths = Vec::with_capacity(rows);
        let mut ends = [vec![], vec![]];
        let mut places = [vec![], vec![]];
        for row in 0..rows {
            let before = places[0].len();
            let ([los, his], [other_los, other_his]) = (one(row)?, other(row)?);
            if let Some(first) = los.first() {
                let mut i = 0;
                let mut j = other_his.partition_point(|hi| hi <= first);
                while i < los.len() && j < other_los.len() {
                    let (lo, hi) = (los[i].max(other_los[j]), his[i].min(other_his[j]));
                    if lo < hi {
                        ends[0].push(lo);
                        ends[1].push(hi);
                        places[0].push(i as i64);
                        places[1].push(j as i64);
                    }
                    // The other can still meet the next of these, if it ends later.
                    if his[i] <= other_his[j] {
                        i += 1;
                    } else {
                        j += 1;
                    }
                }
            }
            lengths.push(places[0].len() - before);
        }
        let met = together(&INTERSECT, lengths, ends, places)?;
        Ok(match is_constant {
            true => ColumnarValue::Scalar(ScalarValue::try_from_array(&met, 0)?),
            false => ColumnarValue::Array(met),
        })
    }
}
