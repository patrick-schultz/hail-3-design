# Compute a matrix product in the prototype

## The problem

Products are where blocks, boxes and stored tiles are needed (`docs/topics/matrix-products.html`).
The prototype computes the relatedness of the samples of a MatrixTable, `K[s, s2] = dot over v of (z[v, s], z[v, s2])`, for any number of samples, by a small plan or in blocks.
In blocks it moves more bytes than it needs, and has the shape of its boxes set by hand (`docs/topics/matrix-products.html#measured`).
`to_numpy` is the only way to get the result.

## Steps

1. Measure a product whose boxes are cut along the strips, so that partial tiles are merged through an exchange.
   Watch how DataFusion's partial aggregates handle several very large values each (`docs/topics/matrix-products.html#risks`).
   At 24,000 samples the exchanges and the copies of the result take nearly as long as the product on two workers.
   Find the copies: a repartition, the final aggregate, the sort by block, and `to_numpy` may each make one.
2. Run experiment 3 of `issues/run-the-first-experiments.md` on it, with boxes of equal volume, and choose the rule for their shape, the rows of a tile and the default limits.
   Rewrite the numbers of the example on `docs/topics/matrix-products.html` for tasks that have a whole worker.
3. Store the smallest form, one byte per entry, and compute `z` after loading (`docs/topics/matrix-products.html#what-is-stored`).
   Compare the two: fewer bytes move, but the computation runs again for every product and has to keep up with a whole worker that multiplies.

## Done when

- The product gives what the model gives, by the small plan and by the plan with tiles, in one process and on workers.
- The computed numbers on `docs/topics/matrix-products.html` are replaced by measured ones, or marked as confirmed.
