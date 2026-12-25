//! The loops that add numbers to groups, one for each form of [`Groups`].
//!
//! They are written so that the compiler makes vector loops of them. A value that is left out is a
//! term of 0, so that no loop branches on a value.

use std::array::from_fn;
use std::ops::Range;

use arrow::array::ArrowNativeTypeOp;
use arrow::buffer::BooleanBuffer;
use arrow::util::bit_chunk_iterator::BitChunks;

use super::Groups;

/// A list is summed in this many sums, value `i` in sum `i % LANES`, which are then added up. The
/// number is part of the result of a sum of floats, so it does not depend on the processor.
const LANES: usize = 16;

/// The values that one word of the mask covers.
const BLOCK: usize = 64;

/// What each value adds to its group.
pub(super) trait Terms<S: ArrowNativeTypeOp>: Copy {
    fn slice(self, range: Range<usize>) -> Self;
    fn get(self, i: usize) -> S;

    /// The sum of the terms of one list.
    fn total(self, list: Range<usize>, kept: Option<&BooleanBuffer>) -> S {
        let mut sums = [S::ZERO; LANES];
        in_lanes(self, list, kept, |_, terms| {
            for (sum, term) in sums.iter_mut().zip(terms) {
                *sum = sum.add_wrapping(term);
            }
        });
        sums.into_iter().fold(S::ZERO, S::add_wrapping)
    }
}

/// Counts the values.
#[derive(Clone, Copy)]
pub(super) struct Ones;

impl<S: ArrowNativeTypeOp> Terms<S> for Ones {
    #[inline]
    fn slice(self, _: Range<usize>) -> Ones {
        self
    }

    #[inline]
    fn get(self, _: usize) -> S {
        S::ONE
    }

    fn total(self, list: Range<usize>, kept: Option<&BooleanBuffer>) -> S {
        S::usize_as(match kept {
            None => list.len(),
            Some(kept) => words(kept, &list)
                .map(|word| word.count_ones() as usize)
                .sum(),
        })
    }
}

/// The values of a column, converted to the type of the state.
#[derive(Clone, Copy)]
pub(super) struct Column<'a, T, F> {
    pub(super) values: &'a [T],
    pub(super) convert: F,
}

impl<T: Copy, S: ArrowNativeTypeOp, F: Fn(T) -> S + Copy> Terms<S> for Column<'_, T, F> {
    #[inline]
    fn slice(self, range: Range<usize>) -> Self {
        Column {
            values: &self.values[range],
            ..self
        }
    }

    #[inline]
    fn get(self, i: usize) -> S {
        (self.convert)(self.values[i])
    }
}

/// Terms times weights. A weight of 0 gives 0, whatever the term.
#[derive(Clone, Copy)]
pub(super) struct Scaled<'a, T, S> {
    pub(super) terms: T,
    pub(super) weights: &'a [S],
}

impl<S: ArrowNativeTypeOp, T: Terms<S>> Terms<S> for Scaled<'_, T, S> {
    #[inline]
    fn slice(self, range: Range<usize>) -> Self {
        Scaled {
            terms: self.terms.slice(range.clone()),
            weights: &self.weights[range],
        }
    }

    #[inline]
    fn get(self, i: usize) -> S {
        let weight = self.weights[i];
        let term = self.terms.get(i).mul_wrapping(weight);
        if weight.is_zero() { S::ZERO } else { term }
    }
}

/// Add each value that is kept to its group.
pub(super) fn add<S: ArrowNativeTypeOp>(
    state: &mut [S],
    groups: Groups,
    terms: impl Terms<S>,
    kept: Option<&BooleanBuffer>,
) {
    match groups {
        Groups::Explicit(groups) => {
            in_lanes(terms, 0..groups.len(), kept, |values, terms| {
                for (&group, term) in groups[values].iter().zip(terms) {
                    state[group] = state[group].add_wrapping(term);
                }
            });
        }
        Groups::Runs { groups, offsets } => {
            for (&group, list) in groups.iter().zip(offsets.windows(2)) {
                state[group] = state[group].add_wrapping(terms.total(range(list), kept));
            }
        }
        Groups::Ramps { first, offsets } => {
            for (&first, list) in first.iter().zip(offsets.windows(2)) {
                let list = range(list);
                let state = &mut state[first..first + list.len()];
                in_blocks(list.clone(), kept, |block, word| {
                    let state = &mut state[block.start - list.start..block.end - list.start];
                    let terms = terms.slice(block);
                    for (i, sum) in state.iter_mut().enumerate() {
                        *sum = sum.add_wrapping(masked(terms.get(i), word, i));
                    }
                });
            }
        }
    }
}

fn range(offsets: &[i32]) -> Range<usize> {
    offsets[0].cast_unsigned() as usize..offsets[1].cast_unsigned() as usize
}

/// The term, or 0 if bit `i` of `word` is not set. No word keeps every term.
#[inline]
fn masked<S: ArrowNativeTypeOp>(term: S, word: Option<u64>, i: usize) -> S {
    match word {
        Some(word) if word & (1 << i) == 0 => S::ZERO,
        _ => term,
    }
}

/// Call `f` with the terms of a range, `LANES` at a time. A term that is not kept is 0, and so are
/// those past the end of the range.
#[inline]
fn in_lanes<S: ArrowNativeTypeOp>(
    terms: impl Terms<S>,
    range: Range<usize>,
    kept: Option<&BooleanBuffer>,
    mut f: impl FnMut(Range<usize>, [S; LANES]),
) {
    in_blocks(range, kept, |block, word| {
        for start in block.clone().step_by(LANES) {
            let end = block.end.min(start + LANES);
            let terms = terms.slice(start..end);
            let mut lanes: [S; LANES] = if end - start == LANES {
                from_fn(|lane| terms.get(lane))
            } else {
                from_fn(|lane| {
                    if lane < end - start {
                        terms.get(lane)
                    } else {
                        S::ZERO
                    }
                })
            };
            if let Some(word) = word {
                let word = word >> (start - block.start);
                lanes = from_fn(|lane| masked(lanes[lane], Some(word), lane));
            }
            f(start..end, lanes);
        }
    });
}

/// Call `f` for each block of a range that keeps a value, with the bits of the block if it does not
/// keep them all.
#[inline]
fn in_blocks(
    range: Range<usize>,
    kept: Option<&BooleanBuffer>,
    mut f: impl FnMut(Range<usize>, Option<u64>),
) {
    let mut words = kept.map(|kept| words(kept, &range));
    for start in range.clone().step_by(BLOCK) {
        let word = words
            .as_mut()
            .map(|words| words.next().expect("a word for each block"));
        if word != Some(0) {
            let word = word.filter(|&word| word != u64::MAX);
            f(start..range.end.min(start + BLOCK), word);
        }
    }
}

/// The bits of a range, a word for each block.
fn words<'a>(kept: &'a BooleanBuffer, range: &Range<usize>) -> impl Iterator<Item = u64> + use<'a> {
    let words = BitChunks::new(kept.values(), kept.offset() + range.start, range.len());
    words.iter().chain([words.remainder_bits()])
}
