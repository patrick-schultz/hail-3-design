//! Functions over the lists that hold nested variables.

use std::sync::{Arc, LazyLock};

use arrow::array::{Array, ArrayRef, AsArray, ListArray, NullBufferBuilder, UInt64Array};
use arrow::buffer::OffsetBuffer;
use arrow::compute::{take, take_arrays};
use arrow::datatypes::{DataType, Field, FieldRef, Int64Type};
use datafusion_common::{Result, exec_datafusion_err, exec_err, plan_err};
use datafusion_expr::expr::{HigherOrderFunction, LambdaVariable};
use datafusion_expr::expr_fn::lambda;
use datafusion_expr::{
    ColumnarValue, Expr as DfExpr, HigherOrderFunctionArgs, HigherOrderReturnFieldArgs,
    HigherOrderSignature, HigherOrderUDF, HigherOrderUDFImpl, LambdaParametersProgress,
    ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, ValueOrLambda, Volatility,
};

use crate::flat::Flat;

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
/// gives an `NA` element.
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
        let mut indices: Vec<u64> = Vec::new();
        let mut known = NullBufferBuilder::new(0);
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
        let values = take(list.values(), &indices, None)?;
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
