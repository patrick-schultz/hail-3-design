//! Each kernel gives what a loop gives.

use proptest::prelude::*;

use crate::tiles::{add_gram, add_half_gram, mirror};

/// Whole numbers, whose products and sums are exact.
fn cells(count: usize, seed: usize) -> Vec<f64> {
    let cell = |i: usize| f64::from(u8::try_from((i * 7 + seed) % 23).unwrap()) - 11.0;
    (0..count).map(cell).collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(60))]

    /// Most are large enough to be cut into pieces for several threads.
    #[test]
    fn a_product_is_added_to_what_there_is(
        rows in 0..40_usize,
        cols in 0..200_usize,
        others in 0..200_usize,
        seed in 0..23_usize,
    ) {
        let (x, y) = (cells(rows * cols, seed), cells(rows * others, seed + 5));
        let expected = |start: &[f64], y: &[f64], others: usize| {
            let mut cells = start.to_vec();
            for row in 0..rows {
                for i in 0..cols {
                    for j in 0..others {
                        cells[i * others + j] += x[row * cols + i] * y[row * others + j];
                    }
                }
            }
            cells
        };
        let start = cells(cols * others, 3);
        let mut found = start.clone();
        add_gram(&mut found, &x, &y, rows);
        prop_assert!(found == expected(&start, &y, others));

        let mut whole = vec![1.0; cols * cols];
        let expected = expected(&whole, &x, cols);
        add_half_gram(&mut whole, &x, rows);
        mirror(&mut whole, cols);
        prop_assert!(whole == expected);
    }
}
