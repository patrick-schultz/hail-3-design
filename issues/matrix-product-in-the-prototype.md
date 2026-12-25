# Compute a matrix product in the prototype

## The problem

Products are where blocks, boxes and tiles are needed (`docs/topics/matrix-products.html`), and none of the three is built.
The relatedness of the samples of a dense MatrixTable, `K[s, s2] = sum over v of z[v, s] * z[v, s2]`, needs all of them and nothing sparse.

## Steps

1. Build the small case, where each strip is multiplied in the pass that makes it (`docs/topics/matrix-products.html#small-products`). It needs `dot` with a tile as its state, and no file.
2. Store the input as tiles by strip and column block, one byte per entry (`docs/topics/matrix-products.html#what-is-stored`).
3. List the products, cut the list into boxes, and load the tiles in the scan (`docs/modules/schedule.html#tasks-are-boxes`, `docs/modules/tiles.html#loading`).
4. Merge the partial tiles through an exchange. Watch how DataFusion's partial aggregates handle a few very large values, which nobody has looked at (`docs/topics/matrix-products.html#risks`).
5. Run experiment 4 of `issues/run-the-first-experiments.md` on it, and choose the default limits.

## Done when

- The product gives what the model gives, by the small plan and by the plan with tiles, in one process and on workers.
- The computed numbers on `docs/topics/matrix-products.html` are replaced by measured ones, or marked as confirmed.
