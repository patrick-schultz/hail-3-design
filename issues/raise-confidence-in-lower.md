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
The tables on `docs/modules/lower.html` fell short in these places.

Forms with no row, or the wrong one:

1. **A Compact on a dimension that several relations span.**
   `filter_cols` filters `C`, stored as rows, and `E`, stored as lists.
   The table says a gather through a Compact's dimension map is "nothing: the plan already carries both sides in the same rows".
   Here the kept positions are computed from `C` and have to reach `E` by a join, then a `take`.
   The same holds for a row filter whenever `R` and `E` are not one zipped scan.
2. **Reading `C` as lists.**
   `K` turns one row per column into one row of lists, and `out` turns it back.
   The first is a Collect with no parent, the second an Unnest of several fields.
   `schedule` has to insert both, and to do so it must know the layout of a computed frame (`docs/modules/layout.html#layouts-on-frame-types`).
   `K` also needs each column's physical position, which the IR does not name (`docs/modules/frames.html#dimension-map-physical-form`).
3. **A reduce-by that stays inside one row.**
   The table gives a grouped list aggregate, a `γ`.
   When the row is kept and all its entries are in one list, it is a `π` with `over(by(A))`.
4. **A scan that stitches column blocks.**
   The tables assume `E` has one row per (row, column block).
   In the full-width shape it has one row per row, because the column-block variable is not subscripted either.

Questions for the passes before `lower`:

5. **Who writes `by(A)`?**
   The Hail 2 layer emits a Group, two reduce-bys and a dictionary; the scheduled form names one kernel.
   The rule that cheap plans are selected by what is written means `schedule` must recognize the shape, or the Hail 2 layer must emit it.
   This belongs to `docs/modules/schedule.html#kernel-vocabulary`.
6. **Which weight creates a dictionary key?**
   In Hail 2 `filter(p, group_by(k, A))` creates no key for an element that `p` drops, and `group_by(k, filter(p, A))` does.
   Weights multiply, so one combined weight loses the difference.
   `by` needs the outer weight apart from the inner one, and a filtered entry belongs to the outer.
7. **What does a restricted read return along a dimension held in lists?**
   Repeating a `σ` is harmless; repeating a `take` is not, because the positions change.
   If `restrict` puts the column restriction on the read and leaves the Compact, the two must agree on whether the lists are already shortened.
8. **How do two plans refer to one frame?**
   Writing `mt` gives the filtered entries two consumers.
   `LoweredAction` holds a plan per frame but does not say when a frame is materialized or how another plan reads it, and nothing in the scheduled IR records that choice.
9. **An error behind a moved filter.**
   `qc['A']` raises when the key is absent.
   DataFusion may merge that filter with `AF > 0.01` and reorder the two, so it could raise on a row the first filter drops.
   This is a case for `issues/expression-error-contract.md`.

Items 1, 7 and 8 are the ones that could change the design: each is a fact a reader needs to predict the plan and cannot yet find in the scheduled frame.

## The fallback

Fewer, more specific nodes, down to the previous design at the git tag `whole-dataset-nodes` (`docs/modules/frames.html#frames-first`).

## Done when

Each step has either a written result on the pages or a recorded reason the frame IR needs changing.
