# Fix two statements about optional operands and floating-point sums

Reading the papers on sparse alignment and reproducible sums turned up one kernel that says too little, and one contract that says too much.

## A miss has to be told from a stored `NA`

When one of two nested operands is optional, the required one is walked, and a coordinate that the other does not store reads the fill (`docs/modules/combine.html#aligning-nested`).
`places_of` gives `NA` for such a miss, which then looks like a stored `NA`, and `intersect` in `docs/modules/fibers.html#interface` returns matches only.

1. Add a kernel to `fibers` that also marks the misses, kept apart from a stored `NA`.

## The distributed contract is too strong for floating-point sums

`docs/modules/distributed.html#contract` says that a result equals running the plan in one process.
The same page says, under work at run time, that the last digits of floating-point sums can differ between runs, and that DataFusion's exchanges may already cause it.

1. Check whether they do: run one float sum through an exchange many times and compare the bits.
2. Either allow for rounding in the contract, or adopt a sum that does not depend on order.
   Measure the second against the plain loop before choosing it.

## Done when

- `docs/modules/fibers.html#interface` describes the look-up with misses.
- `docs/modules/distributed.html#contract` holds for floating-point sums as written.
