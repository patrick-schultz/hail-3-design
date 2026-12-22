# Explore describing layouts as index statements

Decides: `docs/modules/layout.html#layouts-as-statements`

## The question

Can a layout be stated in the IR's own notation, as a statement that defines the logical field from the arrays that are stored?
If it can, "lower a statement over a sparse input" becomes "substitute the layout's definition, then lower the result", and layouts stop being a separate vocabulary with their own primitives.

## Where the idea comes from

The design under discussion has one general node, the index statement: inputs, a body, dimensions to reduce, aggregators.
A dimension map, a field whose values are coordinates of another dimension, may appear in a subscript.
Read through it and the statement is a gather; write through it and it is a scatter with a reduction.

Insum (Won, Ahrens, Emer, Amarasinghe, arXiv:2510.17505) uses the same notation to describe a sparse format.
A coordinate-format matrix is a dense statement over its stored elements `p`, with the row and column arrays as index arrays:

```
X[row_of[p], col_of[p]] = V[p]
```

## What each layout would have to look like

Only the first of these is taken from the paper. The rest are guesses to be tested.

- **Sparse, by coordinate.** As above. Coordinates that no `p` writes read as the fill.
- **Dense, nested.** `X[r, c] = L[r][c]`, where `L` holds one list per row.
- **Tile grid.** `X[r, c] = T[r / 4096, c / 4096][r % 4096, c % 4096]`. This needs arithmetic in a subscript.
- **Run.** One stored block `b` covers an interval: `X[lo[b] .. hi[b], sample_of[b]] = V[b]`. This writes through a range, which Insum does not have.
- **Bitmap.** `X[r, c] = V[rank(mask, r, c)]` where the mask is set. This needs a prefix count.
- **Fill.** Insum initializes the output to zero. We need "initialized to the fill", for a fill of `NA` or a constant.

## What to find out

- Whether run, bitmap and tile layouts fit without stretching the notation past what a person can read.
- Whether substituting a definition and lowering the result reaches the fast paths, or only gives a correct slow path. The paper lowers in three steps (gather, dense einsum, scatter) and then fuses them; our equivalent is a join, a coiteration and a grouped aggregate.
- How this relates to the ten layout primitives on `docs/modules/primitives.html`. Are they what the substituted statements lower to, or does this replace them?
- Whether a definition carries what the TACO format abstraction calls capabilities: can this level be iterated in order, can it be looked up by coordinate.
- Whether placement (top-level or nested) is part of the definition or stays a separate choice.
- Whether a layout conversion becomes "evaluate one definition, write through another".
- What a writer needs: the definition read backwards.

## Why it might not be worth it

- The current vocabulary (format, placement, coordinate kind, tile grid, fill) is small and already matches the storage design.
- The frame IR has a rule that a person can look at it and know how it lowers. Substituted statements may be harder to read than "this input is sparse".

## Done when

- Each layout in `docs/modules/layout.html` is either written as a statement or shown not to fit.
- There is a recommendation: adopt it for all layouts, adopt it as the description while keeping the primitives as the implementation, or drop it.
- The decision block is marked decided with that recommendation.
