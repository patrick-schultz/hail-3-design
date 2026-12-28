# Compute a matrix product in the prototype

## The problem

Products are where blocks, boxes and stored tiles are needed (`docs/topics/matrix-products.html`).
A frame can be stored as tiles and read back (`docs/topics/matrix-products.html#how-tiles-are-stored`), but `schedule` does not ask for it yet, and nothing multiplies the tiles.
The prototype computes the relatedness of the samples of a MatrixTable, `K[s, s2] = dot over v of (z[v, s], z[v, s2])`, only if a worker can hold the whole of `K` (`docs/topics/matrix-products.html#small-products`).
More samples need all three, and nothing sparse.

## Steps

1. List the products and cut the list into boxes, whose shape is set by hand at first.
   The statement reads the tiles `G[st, cb]` and `G[st, cb2]` itself, and its boxes are a mark on it, so that erasing the schedule gives the product back.
   The list is made by `lower`, and is not a frame of the IR. Replace the frame `B[b, i]` on `docs/topics/matrix-products.html#example`, which means nothing without its schedule.
   A box has a whole worker, and each product is one call with every thread.
   Load the tiles in the scan (`docs/modules/schedule.html#tasks-are-boxes`, `docs/modules/tiles.html#loading`).
   `to_numpy` is the only way to get the result.
   `tmp_dir` has to reach the engine without workers too, as the tiles are stored there.
2. Write a symmetric product as two statements, which needs no property in the IR.
   The first computes the blocks with `cb ≤ cb2`, and is zero elsewhere.
   The second reads those, and the transpose of the mirrored block where `cb > cb2`.
   `schedule` does so when the arguments of `dot` are one expression with the two variables swapped.
   This is step 1 of `issues/symmetric-results-and-two-contract-fixes.md`.
3. Merge the partial tiles through an exchange. Watch how DataFusion's partial aggregates handle several very large values each (`docs/topics/matrix-products.html#risks`).
4. Run experiment 3 of `issues/run-the-first-experiments.md` on it, with boxes of equal volume, and choose the rule for their shape, the rows of a tile and the default limits.
   Rewrite the numbers of the example on `docs/topics/matrix-products.html` for tasks that have a whole worker.
5. Store the smallest form, one byte per entry, and compute `z` after loading (`docs/topics/matrix-products.html#what-is-stored`).
   Compare the two: fewer bytes move, but the computation runs again for every product and has to keep up with a whole worker that multiplies.

## Done when

- The product gives what the model gives, by the small plan and by the plan with tiles, in one process and on workers.
- The computed numbers on `docs/topics/matrix-products.html` are replaced by measured ones, or marked as confirmed.
