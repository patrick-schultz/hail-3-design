//! Functions of a call, which Hail packs into an int32 and DataFusion knows nothing about.

use std::sync::{Arc, LazyLock};

use arrow::array::{ArrayRef, AsArray, Int32Array};
use arrow::datatypes::{DataType, Int32Type};
use datafusion_common::Result;
use datafusion_expr::{
    ColumnarValue, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
};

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
            // Pairs (j, k) with j <= k are numbered along k: (0,0), (0,1), (1,1), (0,2), …
            // A phased call j|k is stored as the pair (j, j + k).
            let (j, k) = pair(representation);
            let k = if phased { k - j } else { k };
            i32::from(j != 0) + i32::from(k != 0)
        }
    }
}

fn pair(index: u32) -> (u32, u32) {
    // The largest k with k (k + 1) / 2 <= index. An index has at most 29 bits, so f64 is exact
    // enough to need no correction beyond the floor.
    let k = ((f64::from(index) * 8.0 + 1.0).sqrt() - 1.0) / 2.0;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "k is between 0 and 2^15"
    )]
    let k = k as u32;
    (index - k * (k + 1) / 2, k)
}
