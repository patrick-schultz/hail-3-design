//! Functions of a call, which Hail packs into an int32 and DataFusion knows nothing about.
//!
//! Hail 2 reads the alleles of a call with a lambda. `n_singletons` and `n_of_kind` stand for two of those
//! until there are lambdas.

use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, BooleanArray, Int32Array, ListArray, PrimitiveArray};
use arrow::array::{GenericListBuilder, StringArray, StringBuilder};
use arrow::buffer::NullBuffer;
use arrow::datatypes::{ArrowPrimitiveType, DataType, Field, Int32Type, Int64Type};
use datafusion_common::Result;
use datafusion_expr::{
    ColumnarValue, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
};

use crate::types::call::{alleles, pack};

/// The functions of this module, which are told apart by what they do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Of {
    NAltAlleles,
    IsHet,
    IsHomVar,
    LgtToGt,
    AlleleKinds,
    NSingletons,
    NSingletonsOfKind,
    NOfKind,
}

pub(super) const ALL: [Of; 8] = [
    Of::NAltAlleles,
    Of::IsHet,
    Of::IsHomVar,
    Of::LgtToGt,
    Of::AlleleKinds,
    Of::NSingletons,
    Of::NSingletonsOfKind,
    Of::NOfKind,
];

pub(super) fn udf(of: Of) -> Arc<ScalarUDF> {
    let arguments = match of {
        Of::NAltAlleles | Of::IsHet | Of::IsHomVar | Of::AlleleKinds => 1,
        Of::LgtToGt | Of::NSingletons => 2,
        Of::NOfKind => 3,
        Of::NSingletonsOfKind => 4,
    };
    Arc::new(ScalarUDF::new_from_impl(CallFunction {
        of,
        signature: Signature::any(arguments, Volatility::Immutable),
    }))
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct CallFunction {
    of: Of,
    signature: Signature,
}

impl ScalarUDFImpl for CallFunction {
    fn name(&self) -> &str {
        match self.of {
            Of::NAltAlleles => "n_alt_alleles",
            Of::IsHet => "is_het",
            Of::IsHomVar => "is_hom_var",
            Of::LgtToGt => "lgt_to_gt",
            Of::AlleleKinds => "allele_kinds",
            Of::NSingletons => "n_singletons",
            Of::NSingletonsOfKind => "n_singletons_of_kind",
            Of::NOfKind => "n_of_kind",
        }
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(match self.of {
            Of::IsHet | Of::IsHomVar => DataType::Boolean,
            Of::AlleleKinds => {
                DataType::List(Arc::new(Field::new_list_field(DataType::Utf8, true)))
            }
            _ => DataType::Int32,
        })
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let columns = args.args.iter().map(|arg| arg.to_array(args.number_rows));
        let columns = columns.collect::<Result<Vec<_>>>()?;
        if self.of == Of::AlleleKinds {
            return Ok(ColumnarValue::Array(allele_kinds(columns[0].as_list())));
        }
        let calls = columns[0].as_primitive::<Int32Type>();
        let values: ArrayRef = match self.of {
            Of::NAltAlleles => Arc::new(calls.unary::<_, Int32Type>(n_alt)),
            Of::IsHet => Arc::new(where_call(calls, is_het)),
            Of::IsHomVar => Arc::new(where_call(calls, is_hom_var)),
            Of::LgtToGt => Arc::new(lgt_to_gt(calls, columns[1].as_list())),
            Of::NSingletons => {
                let counts = Elements::<Int64Type>::new(&columns[1]);
                count_alleles(calls, &columns[1..], |row, allele| {
                    Some(counts.at(row, allele)? == 1)
                })
            }
            Of::NOfKind => {
                let kinds = Kinds::new(&columns[1], &columns[2]);
                count_alleles(calls, &columns[1..], |row, allele| kinds.is(row, allele))
            }
            Of::NSingletonsOfKind => {
                let counts = Elements::<Int64Type>::new(&columns[1]);
                let kinds = Kinds::new(&columns[2], &columns[3]);
                count_alleles(calls, &columns[1..], |row, allele| {
                    Some(counts.at(row, allele)? == 1 && kinds.is(row, allele)?)
                })
            }
            Of::AlleleKinds => unreachable!("it has no call"),
        };
        Ok(ColumnarValue::Array(values))
    }
}

fn where_call(calls: &Int32Array, is: fn(i32) -> bool) -> BooleanArray {
    BooleanArray::from_unary(calls, is)
}

fn n_alt(call: i32) -> i32 {
    alleles(call).map(|allele| i32::from(allele != 0)).sum()
}

fn is_het(call: i32) -> bool {
    let mut each = alleles(call);
    matches!((each.next(), each.next()), (Some(j), Some(k)) if j != k)
}

/// Whether there are alleles, and all are one that is not the reference allele.
fn is_hom_var(call: i32) -> bool {
    let mut each = alleles(call);
    each.next()
        .is_some_and(|first| first != 0 && each.all(|other| other == first))
}

/// The calls, with each allele replaced by the element at its place in `local`. It is `NA` where there is no
/// such allele, where Hail 2 raises. A call with only the reference allele is as it was.
fn lgt_to_gt(calls: &Int32Array, local: &ListArray) -> Int32Array {
    let elements = Elements::<Int32Type>::new_from(local);
    let of = |(row, call): (usize, Option<i32>)| {
        let call = call?;
        if n_alt(call) == 0 {
            return Some(call);
        }
        if local.is_null(row) {
            return None;
        }
        let mut mapped = [0; 2];
        let mut ploidy = 0;
        for allele in alleles(call) {
            mapped[ploidy] = u32::try_from(elements.at(row, allele)?).ok()?;
            ploidy += 1;
        }
        pack(&mapped[..ploidy], call & 1 == 1)
    };
    calls.iter().enumerate().map(of).collect()
}

/// The lists of a column, whose elements are read by the row and the place.
struct Elements<'a, T: ArrowPrimitiveType> {
    offsets: &'a [i32],
    values: &'a PrimitiveArray<T>,
}

impl<'a, T: ArrowPrimitiveType> Elements<'a, T> {
    fn new(lists: &'a ArrayRef) -> Elements<'a, T> {
        Elements::new_from(lists.as_list())
    }

    fn new_from(lists: &'a ListArray) -> Elements<'a, T> {
        Elements {
            offsets: lists.value_offsets(),
            values: lists.values().as_primitive(),
        }
    }

    fn at(&self, row: usize, place: u32) -> Option<T::Native> {
        let at = place_in(self.offsets, row, place)?;
        self.values.is_valid(at).then(|| self.values.value(at))
    }
}

fn place_in(offsets: &[i32], row: usize, place: u32) -> Option<usize> {
    let [start, end] = [offsets[row], offsets[row + 1]].map(|at| at.cast_unsigned() as usize);
    Some(start + place as usize).filter(|at| *at < end)
}

/// Whether an allele has the kind that is asked for on its row.
struct Kinds<'a> {
    offsets: &'a [i32],
    values: &'a StringArray,
    asked: &'a StringArray,
}

impl<'a> Kinds<'a> {
    fn new(kinds: &'a ArrayRef, asked: &'a ArrayRef) -> Kinds<'a> {
        let kinds = kinds.as_list::<i32>();
        Kinds {
            offsets: kinds.value_offsets(),
            values: kinds.values().as_string(),
            asked: asked.as_string(),
        }
    }

    fn is(&self, row: usize, allele: u32) -> Option<bool> {
        let at = place_in(self.offsets, row, allele)?;
        let is_known = self.values.is_valid(at);
        is_known.then(|| self.values.value(at) == self.asked.value(row))
    }
}

/// How many alleles that are not the reference allele are counted. One that `is` knows nothing of is not. The
/// result is `NA` where the call or one of the `others` is.
fn count_alleles(
    calls: &Int32Array,
    others: &[ArrayRef],
    is: impl Fn(usize, u32) -> Option<bool>,
) -> ArrayRef {
    let nulls = others.iter().map(|other| other.nulls());
    let nulls = NullBuffer::union_many(nulls.chain([calls.nulls()]));
    let counts = calls.values().iter().enumerate().map(|(row, &call)| {
        if nulls.as_ref().is_some_and(|nulls| nulls.is_null(row)) {
            return 0;
        }
        let counted = alleles(call).filter(|&allele| allele != 0 && is(row, allele) == Some(true));
        i32::try_from(counted.count()).expect("at most 2")
    });
    Arc::new(Int32Array::new(counts.collect(), nulls))
}

/// What each allele is next to the first one, which is `ref`.
fn allele_kinds(alleles: &ListArray) -> ArrayRef {
    let mut kinds = GenericListBuilder::<i32, _>::new(StringBuilder::new());
    for row in 0..alleles.len() {
        if alleles.is_null(row) {
            kinds.append_null();
            continue;
        }
        let each = alleles.value(row);
        let mut each = each.as_string::<i32>().iter();
        if let Some(reference) = each.next() {
            kinds.values().append_value("ref");
            for allele in each {
                let kind = reference.map(|reference| kind_of(reference, allele));
                kinds.values().append_option(kind.flatten());
            }
        }
        kinds.append(true);
    }
    Arc::new(kinds.finish())
}

/// Hail 2's `numeric_allele_type`, with a SNP split into transitions and transversions.
fn kind_of(reference: &str, allele: Option<&str>) -> Option<&'static str> {
    let is_bases = |of: &str| !of.is_empty() && of.bytes().all(|base| b"ACGTNM".contains(&base));
    if !is_bases(reference) {
        return Some("other");
    }
    allele.map(|allele| match is_bases(allele) {
        true => kind_of_bases(reference, allele),
        false if allele == "*" => "star",
        false => {
            let is_symbolic = allele.starts_with(['.', '<'])
                || allele.ends_with(['.', '>'])
                || allele.contains(['[', ']']);
            if is_symbolic { "symbolic" } else { "other" }
        }
    })
}

fn kind_of_bases(reference: &str, allele: &str) -> &'static str {
    let is_one_first = reference.as_bytes()[0] == allele.as_bytes()[0];
    if reference.len() == allele.len() {
        let pairs = reference.bytes().zip(allele.bytes());
        let mut differ = pairs.filter(|(a, b)| a != b);
        return match (differ.next(), differ.next()) {
            (Some((b'A', b'G') | (b'G', b'A') | (b'C', b'T') | (b'T', b'C')), None) => "ti",
            (Some(_), None) => "tv",
            (None, _) if reference.len() == 1 => "other",
            _ => "mnp",
        };
    }
    if reference.len() < allele.len() && is_one_first && allele.ends_with(&reference[1..]) {
        return "ins";
    }
    if is_one_first && reference.ends_with(&allele[1..]) {
        return "del";
    }
    "complex"
}
