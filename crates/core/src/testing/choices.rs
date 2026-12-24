//! The source of every generated value.

use std::fmt;

use proptest::collection::vec;
use proptest::prelude::*;

/// A finite list of numbers to draw from. When it runs out every draw is 0, so a generator should
/// let 0 mean the simplest choice, and must not loop until it draws something else.
#[derive(Debug)]
pub struct Choices {
    numbers: std::vec::IntoIter<u32>,
}

impl Choices {
    pub fn new(numbers: Vec<u32>) -> Choices {
        Choices {
            numbers: numbers.into_iter(),
        }
    }

    /// A number from 0 to `n - 1`.
    ///
    /// # Panics
    ///
    /// If `n` is 0.
    pub fn below(&mut self, n: usize) -> usize {
        self.numbers.next().unwrap_or(0) as usize % n
    }

    /// True in about one of `n` draws.
    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == n - 1
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Whatever `build` makes of up to `size` choices. Most lists are of that size, because a short one
/// leaves the end of a large value all zeros.
pub fn generated<T: fmt::Debug>(
    size: usize,
    build: impl Fn(&mut Choices) -> T,
) -> impl Strategy<Value = T> {
    prop_oneof![
        1 => vec(any::<u32>(), 0..=size),
        4 => vec(any::<u32>(), size),
    ]
    .prop_map(move |numbers| build(&mut Choices::new(numbers)))
}
