# Track which fields can be `NA`

## The problem

A plan may skip a zero block of `A` in `A * B` only if `B` is never `NA` (`docs/topics/why-layouts.html#required-fields`).
Nothing in the prototype says so of a field: every type admits `NA`, and every Arrow field is nullable.

## Steps

1. Put the mark on the fields of a frame, and derive it for each expression.
   Each function declares whether it can give `NA` when no argument is `NA`, and each aggregator whether its result can be.
   A read through an index field that can be `NA`, or of a field whose fill is `NA`, is not required.
2. Say where the mark of a stored field comes from: what the writer derived, or a check as the values are written.
3. Let a declared annihilator ask that the other arguments are required, and use it in `combine::decide` (`crates/core/src/combine.rs`).
   Add 0 for `*`, and test it against the model with fields of both kinds.
   Each input is decided by itself: skipping where `A` has no block needs `B` required, and the other way round.
4. Do the same for a matrix product.
   `dot` skips only `NA`, a `sum` of floats does not skip 0.0 because of -0.0 (`crates/core/src/aggregators/leaves.rs`), and `decide` never skips for an aggregator with two arguments.
5. State the assumption about `NaN` and infinite values where a matrix is stored with its zeros left out (`docs/topics/why-layouts.html#zeros-left-out`).
   Decide whether a write checks it, which costs one look at each value.
6. See what else gains: `is_defined` of a required field is a constant, and the Arrow field can be declared non-nullable, which DataFusion reads.

## Done when

- `A * B` over two block-sparse inputs that are required is scheduled as an inner join.
  With one of them required, the blocks that the other lacks are skipped and the rest are visited, and with neither all are.
- `A @ B` over two block-sparse inputs multiplies only the pairs of blocks that both have.
- A wrong declaration fails a test.
