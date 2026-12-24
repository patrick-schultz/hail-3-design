//! Functions over the lists that hold nested variables.

use std::sync::{Arc, LazyLock};

use arrow::array::{Array, ArrayRef, AsArray, ListArray, UInt64Array};
use arrow::buffer::{NullBuffer, OffsetBuffer};
use arrow::compute::{concat, take, take_arrays};
use arrow::datatypes::{DataType, Field, FieldRef, Int64Type};
use datafusion_common::{Result, exec_err, plan_err};
use datafusion_expr::expr::{HigherOrderFunction, LambdaVariable};
use datafusion_expr::expr_fn::lambda;
use datafusion_expr::{
    ColumnarValue, Expr as DfExpr, HigherOrderFunctionArgs, HigherOrderReturnFieldArgs,
    HigherOrderSignature, HigherOrderUDF, HigherOrderUDFImpl, LambdaParametersProgress,
    ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, ValueOrLambda, Volatility,
};

/// The value of `body` at each place of some lists, which have one length on each row. `body` reads
/// element `i` of the lists as `element(i, ..)`, and columns as they are. A row where a list is `NA`
/// has no list.
///
/// It is DataFusion's `array_transform` over several lists.
pub fn zip_map(lists: Vec<DfExpr>, body: DfExpr) -> DfExpr {
    static ZIP_MAP: LazyLock<Arc<HigherOrderUDF>> = LazyLock::new(|| {
        Arc::new(HigherOrderUDF::new_from_impl(ZipMap {
            signature: HigherOrderSignature::variadic_any(Volatility::Immutable),
        }))
    });
    let params: Vec<String> = (0..lists.len()).map(|i| format!("x{i}")).collect();
    let args = lists.into_iter().chain([lambda(params, body)]).collect();
    DfExpr::HigherOrderFunction(HigherOrderFunction::new(Arc::clone(&ZIP_MAP), args))
}

/// An element of list `i`, in the body of a [`zip_map`].
pub fn element(i: usize, ty: &DataType) -> DfExpr {
    let name = format!("x{i}");
    let field = Arc::new(Field::new(&name, ty.clone(), true));
    DfExpr::LambdaVariable(LambdaVariable::new(name, Some(field)))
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
        let lists = Flat::new(&lists)?;
        let elements: Vec<_> = lists
            .elements
            .iter()
            .map(|array| || Ok(Arc::clone(array)))
            .collect();
        let elements: Vec<&dyn Fn() -> Result<ArrayRef>> =
            elements.iter().map(|array| array as _).collect();
        let values = body
            .evaluate(&elements, |columns| {
                Ok(take_arrays(columns, &lists.rows(), None)?)
            })?
            .into_array(lists.offsets.last().cast_unsigned() as usize)?;
        let element = Arc::new(Field::new_list_field(values.data_type().clone(), true));
        let list = ListArray::try_new(element, lists.offsets, values, lists.nulls)?;
        Ok(ColumnarValue::Array(Arc::new(list)))
    }
}

/// Lists with one length on each row, as the elements of each and one set of offsets, from 0. A row
/// where any list is `NA` has no elements.
struct Flat {
    elements: Vec<ArrayRef>,
    offsets: OffsetBuffer<i32>,
    nulls: Option<NullBuffer>,
}

impl Flat {
    fn new(lists: &[ArrayRef]) -> Result<Flat> {
        let lists: Vec<&ListArray> = lists.iter().map(|list| list.as_list()).collect();
        let Some(first) = lists.first() else {
            return exec_err!("zip_map needs a list");
        };
        let nulls = NullBuffer::union_many(lists.iter().map(|list| list.nulls()));
        let is_null = |row| nulls.as_ref().is_some_and(|nulls| nulls.is_null(row));
        let mut lengths = Vec::with_capacity(first.len());
        for row in 0..first.len() {
            if is_null(row) {
                lengths.push(0);
                continue;
            }
            let length = first.value_length(row);
            if let Some(other) = lists.iter().find(|list| list.value_length(row) != length) {
                let other = other.value_length(row);
                return exec_err!("the lists on one row have lengths {length} and {other}");
            }
            lengths.push(length.cast_unsigned() as usize);
        }
        let offsets = OffsetBuffer::<i32>::from_lengths(lengths);
        let elements = lists
            .iter()
            .map(|list| {
                let start = list.value_offsets()[0];
                let end = list.value_offsets()[list.len()];
                if end - start == offsets.last() {
                    // Nothing is left out, so the elements are already in a row.
                    let length = (end - start).cast_unsigned() as usize;
                    return Ok(list.values().slice(start.cast_unsigned() as usize, length));
                }
                let kept: Vec<ArrayRef> = (0..list.len())
                    .filter(|&row| !is_null(row))
                    .map(|row| list.value(row))
                    .collect();
                let kept: Vec<&dyn Array> = kept.iter().map(AsRef::as_ref).collect();
                if kept.is_empty() {
                    return Ok(list.values().slice(0, 0));
                }
                Ok(concat(&kept)?)
            })
            .collect::<Result<_>>()?;
        Ok(Flat {
            elements,
            offsets,
            nulls,
        })
    }

    /// The row of each element.
    fn rows(&self) -> UInt64Array {
        let rows = self.offsets.lengths().enumerate();
        UInt64Array::from_iter_values(
            rows.flat_map(|(row, length)| std::iter::repeat_n(row as u64, length)),
        )
    }
}

/// The elements of a list at some places, which are a list of int64 that count from 0. An `NA` place
/// gives an `NA` element.
pub fn take_places(list: DfExpr, places: DfExpr) -> DfExpr {
    static TAKE: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
        Arc::new(ScalarUDF::new_from_impl(TakePlaces {
            signature: Signature::any(2, Volatility::Immutable),
        }))
    });
    TAKE.call(vec![list, places])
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
        Ok(args[0].clone())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let list = args.args[0].to_array(args.number_rows)?;
        let list = list.as_list::<i32>();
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
        let mut indices: Vec<Option<u64>> = Vec::new();
        let mut lengths = Vec::with_capacity(list.len());
        let mut nulls = Vec::with_capacity(list.len());
        for row in 0..list.len() {
            let (places, at) = match (one, each) {
                (Some(places), _) => (places, 0),
                (_, Some(places)) => (places, row),
                (None, None) => return exec_err!("take_places has two arguments"),
            };
            let is_na = list.is_null(row) || places.is_null(at);
            nulls.push(!is_na);
            if is_na {
                lengths.push(0);
                continue;
            }
            let start = i64::from(list.value_offsets()[row]);
            let length = i64::from(list.value_length(row));
            let places = places.value(at);
            for place in places.as_primitive::<Int64Type>() {
                if place.is_some_and(|place| place < 0 || place >= length) {
                    return exec_err!("place {place:?} of a list of {length}");
                }
                indices.push(place.map(|place| (start + place).cast_unsigned()));
            }
            lengths.push(places.len());
        }
        let values = take(list.values(), &UInt64Array::from(indices), None)?;
        let DataType::List(element) = list.data_type() else {
            unreachable!("it was read as a list")
        };
        let taken = ListArray::try_new(
            Arc::clone(element),
            OffsetBuffer::from_lengths(lengths),
            values,
            Some(nulls.into()),
        )?;
        Ok(ColumnarValue::Array(Arc::new(taken)))
    }
}
