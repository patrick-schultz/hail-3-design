# Write the pages in the new notation

## The problem

`docs/topics/notation.html` holds the notation for frames, which the prototype prints and parses.
`docs/modules/frames.html`, `docs/modules/schedule.html`, `docs/modules/layout.html` and `docs/topics/walkthroughs.html` use it.
The examples on other pages are in an older notation, which hides details that change a plan:

- facts of index fields, sharing marks, cuts and the loop order are in comments or banners (`# with up_c`, `# materialize`, `# cut into 3 by rid`, `loops:`);
- two dimensions with one label look the same;
- a reduction is `x[r] = agg over c of …` in one form and `x[r] += agg(…)` in the other;
- `else` is also what a missing row reads as, which is now `fill`;
- `{…}` is also a subscript, `x[r]{k}`, which is now `x[r][map k]`, or `x[r][sparse c]` for a list with only some places.

## Steps

Write the examples on these pages in it.
They have some of the old notation: `docs/index.html`, `docs/modules/aggregators.html`, `docs/modules/combine.html`, `docs/modules/hail2.html`, `docs/modules/hail-python.html`, `docs/modules/lower.html`, `docs/modules/restrict.html`, `docs/modules/tiles.html`, `docs/topics/algebra.html`, `docs/topics/combiner.html`, `docs/topics/continuous-dimensions.html`, `docs/topics/matrix-products.html`, `docs/topics/nested-aggregator-fast-paths.html`, `docs/topics/optimizations.html`, `docs/topics/prior-art.html`, `docs/topics/reordering.html`, `docs/modules/distributed.html`, `docs/topics/run-groups.html` and `docs/topics/statistical-methods.html`.

An example that the prototype can parse gets the class `unscheduled` or `scheduled`, so that a test reads it.

## Done when

- The pages in `docs/` use the new notation, and the checks pass.
- No example that the prototype could parse is left without a class.
