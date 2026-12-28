# Fix two statements about optional operands and floating-point sums

Reading the papers on sparse alignment and reproducible sums turned up two places where the design says too much.

## One optional operand does not need the fallback

`docs/modules/combine.html#aligning-nested` sends a pair of nested operands to the fallback when either is optional.
When only one is, walking the required fiber and looking each coordinate up in the other is enough; a miss reads the fill.
`searchsorted` does the search, but `intersect` in `docs/modules/fibers.html#interface` returns matches only.

1. Split the bullet: one optional operand uses the look-up, and only two optional ones, a union, use the fallback.
2. Add a kernel to `fibers` that also marks the misses, kept apart from a stored `NA`.
3. Note cursors that can seek as the likely shape of the next kernel, if the first experiments show that the fallback is slow.

## The distributed contract is too strong for floating-point sums

`docs/modules/distributed.html#contract` says that a result equals running the plan in one process.
The same page says, under work at run time, that the last digits of floating-point sums can differ between runs, and that DataFusion's exchanges may already cause it.

1. Check whether they do: run one float sum through an exchange many times and compare the bits.
2. Either allow for rounding in the contract, or adopt a sum that does not depend on order.
   Measure the second against the plain loop before choosing it.

## Done when

- `docs/modules/combine.html#aligning-nested` and `docs/modules/fibers.html#interface` describe the look-up with misses.
- `docs/modules/distributed.html#contract` holds for floating-point sums as written.
