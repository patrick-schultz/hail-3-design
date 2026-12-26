# Compute a matrix product in the prototype

## The problem

Products are where blocks, boxes and stored tiles are needed (`docs/topics/matrix-products.html`), and none of the three is built.
The prototype computes the relatedness of the samples of a MatrixTable, `K[s, s2] = dot over v of (z[v, s], z[v, s2])`, only if every task can hold the whole of `K` (`docs/topics/matrix-products.html#small-products`).
More samples need all three, and nothing sparse.

## Steps

1. Store the input as tiles by strip and column block, one byte per entry (`docs/topics/matrix-products.html#what-is-stored`).
2. List the products, cut the list into boxes, and load the tiles in the scan (`docs/modules/schedule.html#tasks-are-boxes`, `docs/modules/tiles.html#loading`).
3. Merge the partial tiles through an exchange. Watch how DataFusion's partial aggregates handle several very large values each (`docs/topics/matrix-products.html#risks`).
4. Run experiment 3 of `issues/run-the-first-experiments.md` on it, and choose the default limits.

## Done when

- The product gives what the model gives, by the small plan and by the plan with tiles, in one process and on workers.
- The computed numbers on `docs/topics/matrix-products.html` are replaced by measured ones, or marked as confirmed.
