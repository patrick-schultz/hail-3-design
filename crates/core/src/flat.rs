//! The elements of several columns of lists that agree on their lengths.

use arrow::array::{Array, ArrayRef, AsArray, ListArray};
use arrow::buffer::{NullBuffer, OffsetBuffer};
use arrow::compute::concat;

/// The elements of each column, and one set of offsets, from 0. A row where any list is `NA` has no
/// elements.
#[derive(Debug)]
pub(crate) struct Flat {
    pub(crate) elements: Vec<ArrayRef>,
    pub(crate) offsets: OffsetBuffer<i32>,
    pub(crate) nulls: Option<NullBuffer>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FlatError {
    #[error("there is no list")]
    NoList,
    #[error("the lists on one row have lengths {0} and {1}")]
    LengthsDiffer(usize, usize),
}

impl Flat {
    pub(crate) fn new<'a>(
        lists: impl IntoIterator<Item = &'a ArrayRef>,
    ) -> Result<Flat, FlatError> {
        let lists: Vec<&ListArray> = lists.into_iter().map(|list| list.as_list()).collect();
        let first = *lists.first().ok_or(FlatError::NoList)?;
        let nulls = NullBuffer::union_many(lists.iter().map(|list| list.nulls()));
        let is_null = |row| nulls.as_ref().is_some_and(|nulls| nulls.is_null(row));
        let length = |list: &ListArray, row| list.value_length(row).cast_unsigned() as usize;
        let mut lengths = Vec::with_capacity(first.len());
        for row in 0..first.len() {
            if is_null(row) {
                lengths.push(0);
                continue;
            }
            let one = length(first, row);
            for list in &lists[1..] {
                let other = length(list, row);
                if other != one {
                    return Err(FlatError::LengthsDiffer(one, other));
                }
            }
            lengths.push(one);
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
                    return list.values().slice(start.cast_unsigned() as usize, length);
                }
                let kept: Vec<ArrayRef> = (0..list.len())
                    .filter(|&row| !is_null(row))
                    .map(|row| list.value(row))
                    .collect();
                let kept: Vec<&dyn Array> = kept.iter().map(AsRef::as_ref).collect();
                if kept.is_empty() {
                    return list.values().slice(0, 0);
                }
                concat(&kept).expect("the parts of one array have one type")
            })
            .collect();
        Ok(Flat {
            elements,
            offsets,
            nulls,
        })
    }
}
