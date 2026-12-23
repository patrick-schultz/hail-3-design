# Raise confidence that `lower` can be built from the frame IR

## The question

The frame IR replaces about twenty node kinds with one index statement.
That moves work into `lower`'s dispatch on a statement's form.
The principle is that a person can lower a scheduled frame to its plan in their head (`docs/modules/lower.html#function-of-the-ir-alone`).
Nothing is built, so this is a bet.

## Steps, cheapest first

1. Write the three walkthrough pipelines (`docs/topics/walkthroughs.html`) as unscheduled frames, then as scheduled frames, and lower each by hand using only the tables on `docs/modules/lower.html`. Record every place a table was not enough. This is also the revision that page is waiting for. Canaries 1 and 2 are done; what they found is below.
2. Write out the forms those tables do not cover: block-sparse products, the interval match under a gather, a statement with three inputs and two shared variables, a gather along a dimension stored in lists when the two sides are blocked differently.
3. Settle the scheduled notation (`docs/modules/schedule.html#risks`): can a block split and a tile be written with the index statement alone? The kernels it may name are the open decision `docs/modules/schedule.html#kernel-vocabulary`.
4. Prototype `lower` for the dense layout against the model, before any other layout exists.

## Found while lowering Canary 1

Canary 1 is written out at `docs/topics/walkthroughs.html#canary-1-chained-multi-dimension-qc`, by hand; no plan was built.
It needed no new node in the IR.
These are still open.

Forms with no row in the tables on `docs/modules/lower.html`:

1. **Reading `C` as lists.**
   `K` turns one row per column into one row of lists, and `out` turns it back.
   The first is a Collect with no parent, the second an Unnest of several fields.
   `schedule` has to insert both, and to do so it must know the layout of a computed frame (`docs/modules/layout.html#layouts-on-frame-types`).
2. **A reduce-by that stays inside one row.**
   The table gives a grouped list aggregate, a `γ`.
   When the row is kept and all its entries are in one list, it is a `π` with `over(by(A))`.
3. **A scan that stitches column blocks.**
   The tables assume `E` has one row per (row, column block).
   In the full-width order it has one row per row, because the column-block variable is not subscripted either.

Questions for the passes before `lower`:

4. **Who writes `by(A)`?**
   The Hail 2 layer emits a Group, two reduce-bys and a dictionary; the scheduled form names one kernel.
   The rule that cheap plans are selected by what is written means `schedule` must recognize the shape, or the Hail 2 layer must emit it.
   This belongs to `docs/modules/schedule.html#kernel-vocabulary`.
5. **Which weight creates a dictionary key?**
   In Hail 2 `filter(p, group_by(k, A))` creates no key for an element that `p` drops, and `group_by(k, filter(p, A))` does.
   Weights multiply, so one combined weight loses the difference.
   `by` needs the outer weight apart from the inner one, and a filtered entry belongs to the outer.

## Found while lowering Canary 2

Canary 2 is written out at `docs/topics/walkthroughs.html#canary-2-continuous-vds-exon-coverage-gt`, by hand; no plan was built.
It needed no new node, and the rules for sharing a relation, stopping a gather and counting joins held.
These are open, and the page takes the first choice named in each.

Forms with no row in the tables on `docs/modules/lower.html`:

1. **A Lookup into a small table of intervals.**
   The table gives `OrderedIntervalJoin`.
   Here the intervals are materialized and searched, in a `π` and an `Unnest`.
   `schedule` has to choose between the two by size and write which.
2. **Two optional inputs in different sparse layouts.**
   The calls are stored by coordinate and `covered` as runs.
   The rule gives a full outer join, which is not built for that pair.
   The page converts each to dense and joins those.
   One scatter over a `Union`, runs first and calls on top, is cheaper, but nothing in the IR says to use it.
3. **A weight over two kept dimensions.**
   `near(v, w)` has to become a list of block pairs and a mask on the tiles.
   `schedule` can only do that if it knows `near` is a band in the dimension's order.
4. **The fill of a reduction.**
   Cells that no input reaches read as the aggregator's empty result.
   `docs/modules/combine.html` gives the fill of a map only.
5. **A product in the pass that makes its input.**
   With few samples a strip is multiplied as soon as it is computed (`docs/modules/schedule.html#product-inputs`).
   The plan is an aggregate over rows of lists whose state is the output tile, and it has to gather rows into a tile before it calls BLAS.
   Neither the form nor the aggregator is described.

Questions for the notation and the passes before `lower`:

6. **What is a filter on a continuous dimension?**
   The page writes a map that returns the fill outside the intervals.
   The alternative is a constructor that makes a smaller dimension, as Compact does.
   The two differ only for a reduction that also counts loci where the data is missing, such as the size of the domain.
   Also, `lookup` takes expressions over a frame, and here the point looked up is the index variable itself.
7. **Do boxes survive DataFusion's planning?**
   Tasks are boxes (`docs/modules/schedule.html#tasks-are-boxes`), and the products are driven by a list of them.
   To check by building the plan for a product: the list's partitioning and order hold through the two joins, the only exchange is between the two phases of the aggregate, and no repartition is added to raise the number of partitions.
   Reducing within a strip first, as coverage does, is right whenever the kept variable follows the order of the reduced one; `schedule` needs that rule written down.
8. **Which fields a join carries.**
   The merge rule covers a statement that makes one row per input row.
   Clipping makes several, and still every row of the result has one row of each input behind it, so all their fields can be carried.
   The rule should say that.
9. **Strips after a filter.**
   `v1` keeps the strips of `v`, so tiles are uneven, and small after an exon filter.
   The products are still right.
   Whether to merge small strips, and how a result is numbered and cut to the regular grid of a Hail 2 BlockMatrix, is not decided.
10. **Computing part of a body before a conversion.**
    `n_alt` runs after the scatter, so whole calls are scattered where one byte would do.
    Moving it below the `if` is a local rewrite that no pass owns.

Canary 3 should also test the rules that decide which fields share a relation (`docs/modules/schedule.html#what-shares-a-relation`) and where a gather stops (`docs/modules/restrict.html#moving-a-gather`).

## The fallback

Fewer, more specific nodes, down to the previous design at the git tag `whole-dataset-nodes` (`docs/modules/frames.html#frames-first`).

## Done when

Each step has either a written result on the pages or a recorded reason the frame IR needs changing.
