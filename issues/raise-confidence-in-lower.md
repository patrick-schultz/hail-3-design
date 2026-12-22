# Raise confidence that `lower` can be built from the frame IR

## The question

The frame IR replaces about twenty node kinds with one index statement.
That moves work into `lower`'s dispatch on a statement's form.
The principle is that a person can read a scheduled frame and know its plan (`docs/modules/lower.html#function-of-the-ir-alone`).
Nothing is built, so this is a bet.

## Steps, cheapest first

1. Write the three walkthrough pipelines (`docs/topics/walkthroughs.html`) as unscheduled frames, then as scheduled frames, and lower each by hand using only the tables on `docs/modules/lower.html`. Record every place a table was not enough. This is also the revision that page is waiting for. Canary 1 is done; what it found is below.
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
   In the full-width shape it has one row per row, because the column-block variable is not subscripted either.

Questions for the passes before `lower`:

4. **Who writes `by(A)`?**
   The Hail 2 layer emits a Group, two reduce-bys and a dictionary; the scheduled form names one kernel.
   The rule that cheap plans are selected by what is written means `schedule` must recognize the shape, or the Hail 2 layer must emit it.
   This belongs to `docs/modules/schedule.html#kernel-vocabulary`.
5. **Which weight creates a dictionary key?**
   In Hail 2 `filter(p, group_by(k, A))` creates no key for an element that `p` drops, and `group_by(k, filter(p, A))` does.
   Weights multiply, so one combined weight loses the difference.
   `by` needs the outer weight apart from the inner one, and a filtered entry belongs to the outer.
6. **An error behind a moved filter.**
   `qc['A']` raises when the key is absent.
   DataFusion may merge that filter with `AF > 0.01` and reorder the two, so it could raise on a row the first filter drops.
   This is a case for `issues/expression-error-contract.md`.

Canaries 2 and 3 should also test the rules that decide which fields share a relation (`docs/modules/schedule.html#what-shares-a-relation`) and where a gather stops (`docs/modules/restrict.html#moving-a-gather`).

## The fallback

Fewer, more specific nodes, down to the previous design at the git tag `whole-dataset-nodes` (`docs/modules/frames.html#frames-first`).

## Done when

Each step has either a written result on the pages or a recorded reason the frame IR needs changing.
