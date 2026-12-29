//! Functions of a call, which Hail packs into an int32 and DataFusion knows nothing about.

use std::sync::{Arc, LazyLock};

use arrow::array::{ArrayRef, AsArray, Int32Array};
use arrow::datatypes::{DataType, Int32Type};
use datafusion_common::Result;
use datafusion_expr::{
    ColumnarValue, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
};

use crate::types::call::pair;

/// The number of alleles of a call that are not the reference allele, 0.
pub fn n_alt_alleles() -> Arc<ScalarUDF> {
    static UDF: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
        Arc::new(ScalarUDF::new_from_impl(NAltAlleles {
            signature: Signature::exact(vec![DataType::Int32], Volatility::Immutable),
        }))
    });
    Arc::clone(&UDF)
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct NAltAlleles {
    signature: Signature,
}

impl ScalarUDFImpl for NAltAlleles {
    fn name(&self) -> &str {
        "n_alt_alleles"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Int32)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let calls = args.args[0].to_array(args.number_rows)?;
        let counts: Int32Array = calls.as_primitive::<Int32Type>().unary(n_alt);
        Ok(ColumnarValue::Array(Arc::new(counts) as ArrayRef))
    }
}

fn n_alt(call: i32) -> i32 {
    let phased = call & 1 == 1;
    let representation = call.cast_unsigned() >> 3;
    match (call >> 1) & 3 {
        0 => 0,
        1 => i32::from(representation != 0),
        _ => {
            let (j, k) = pair(representation);
            let k = if phased { k - j } else { k };
            i32::from(j != 0) + i32::from(k != 0)
        }
    }
}
