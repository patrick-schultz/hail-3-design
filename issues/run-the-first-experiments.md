# Run the first experiments

Decides: `docs/modules/layout.html#vds-placement`

Several choices rest on performance we have not measured (`docs/topics/risks.html`).
Most need layouts or kernels that the prototype does not have yet, and can run on hand-built plans before it does.
Cheapest and highest signal first:

1. **The rest of Canary 1 on a dense MatrixTable**, against Hail 2 and a hand-written Rust loop.
   `over` and `each` are measured (`docs/modules/engine.html#against-hail-2`); `zip_map` and `by` are not, and `by` is not built.
   Tests whether stock DataFusion operators over struct-of-lists stay fast enough with a function on the entries and with groups.
2. **Order and box comparison:** the same Canary 1 plan in the full-width and the blocked order at large *N*, and a per-column statistic with boxes of different heights.
   Tests the L2 cache-locality hypothesis of `docs/topics/optimizations.html#opt-5`, and what cutting a dimension costs.
3. **The shape of a product's boxes**, once tiles are stored in Vortex (`issues/vortex-in-the-prototype.md`).
   Run the matrix product with several boxes of equal volume, from one output block by many strips to a cube, to check the costs on `docs/modules/schedule.html#tasks-are-boxes`.
   Choose the rule for their shape, the rows of a tile and the default limits.
   Rewrite the numbers of the example on `docs/topics/matrix-products.html` for tasks that have a whole worker.
4. **Top-level against nested placement for a VDS's calls and reference blocks:** the same chr22 data stored as one DataFusion row per call or block, and as one row per sample per strip with list columns, on per-sample QC and on conversion to dense tiles.
   Settles the placement decision.
5. **Sparse-fiber alignment:** intersect and union two sparse fibers three ways (walk-and-look-up, a hand-written two-way merge, and unnest, join, pack) at 0.1%, 1% and 10% density and at length ratios of 1:1 and 1:100, with `LA`/`LAD` from a real VDS as one of the inputs.
   Tells us whether the merge kernel is needed (`docs/modules/combine.html`) and where the crossover with look-up is.
6. **DataFusion's sort on wide rows:** one box of a reordering, 64 strips by one column block, sorted on an integer column (`docs/topics/reordering.html#inside-a-task`).
   Run it within memory and with a memory limit that forces it to disk, at several batch sizes, against copying each row to its known place.
   Tells us whether the plan holds up, and which batch size to set.
   On the same rows, cut into two sorted inputs, time DataFusion's `StreamingMergeBuilder`, against merging the keys alone and then taking the entries (`docs/modules/df_ext.html#ordered-union`).
7. **One task of the gVCF combiner:** 1.2 Mb of 4,096 whole-genome files, with the byte ranges known beforehand, parsed, sorted and written as blocks (`docs/topics/combiner.html#combining-gvcfs`).
   Measure the time spent on requests, on parsing and on the sort, and the memory held.
   A few public files read many times under different names are enough.
   Tells us whether an intermediate dataset is needed.
   On the result, measure the share of `LA` with ids and with numbers, and how uneven the strips are in our own format.
8. **The smallest form of a product's input**, also after Vortex: store one byte per entry and compute `z` after loading (`docs/topics/matrix-products.html#what-is-stored`), against storing `z`.
   Fewer bytes move, but the computation runs again for every product and has to keep up with a whole worker that multiplies.

Remove an experiment here when its result is on the page it informs.

## Done when

Every experiment has its result, with the data size and the DataFusion release, on the page it informs, and the placement decision is marked decided.
