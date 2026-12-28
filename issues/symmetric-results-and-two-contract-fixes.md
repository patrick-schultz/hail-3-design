# Say what half of a symmetric result means, and fix two statements

Decides: `docs/modules/frames.html#symmetry`

Reading the papers on symmetric tensors, sparse alignment and reproducible sums turned up three places where the design is wrong or says too much.
The first is a question of meaning; the other two are small.

## Half of a symmetric product reads as zero

Only the products with `cb ≤ cb2` are needed, and the prototype computes all of them (`docs/topics/matrix-products.html#measured`).
If a frame held only those and ended with `else 0.0`, a missing row would read as its fill, so the other half of `K` would read as 0.0, not as the mirrored value.
The scheduled frame would then mean something else than the statement it came from, and no page says how the other half is restored.
The same holds for `kin_n` and `kin_d` on `docs/topics/statistical-methods.html`, and for `rrm` on `docs/topics/walkthroughs.html`.

1. Decide what a frame that stores one triangle means.
   One candidate is a declared property under which a missing block reads as the transpose of its mirror (the redundancy map of `docs/topics/prior-art.html#tensor-compilers`).
   Another is to keep the property out of the IR: a consumer reads the frame through two branches, the stored tile and the transposed tile where `cb < cb2`, or an explicit statement copies the half.
2. Say whether symmetry is declared, or follows from the same input appearing twice in a product.
3. Say what a sink writes, and check that a consumer that reads single entries, such as `kin[s, s2]`, gets the right value in both halves.
4. Correct the three pages, and the boxes in `docs/modules/schedule.html#tasks-are-boxes` if the notation changes.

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

- `docs/modules/frames.html#symmetry` is closed, and the scheduled frames on the pages above mean the same as their statements in both halves.
- `docs/modules/combine.html#aligning-nested` and `docs/modules/fibers.html#interface` describe the look-up with misses.
- `docs/modules/distributed.html#contract` holds for floating-point sums as written.
