# Raise confidence that `lower` can be built from the frame IR

## The question

The frame IR replaces about twenty node kinds with one index statement.
That moves work into `lower`'s dispatch on a statement's form.
The principle is that a person can lower a scheduled frame to its plan in their head (`docs/modules/lower.html#function-of-the-ir-alone`).
The prototype has the dense forms that need no join, and they hold (`docs/modules/lower.html#risks`). The rest is a bet.

## Steps, cheapest first

1. Write the three walkthrough pipelines (`docs/topics/walkthroughs.html`) as unscheduled frames, then as scheduled frames, and lower each by hand using only the tables on `docs/modules/lower.html`. Record every place a table was not enough. All three are done, and written with two brackets (`docs/modules/schedule.html#two-brackets`); what they found and is still open is below.
2. Write out the forms those tables do not cover: block-sparse products, the interval match under a gather, a statement with three inputs and two shared variables, a gather along a dimension stored in lists when the two sides are blocked differently.
3. Add the dense forms that join to the prototype: two relations in one statement, an aggregate with keys, and a large frame that is not a value.

## Found while lowering Canary 1

Canary 1 is written out at `docs/topics/walkthroughs.html#canary-1-chained-multi-dimension-qc`, by hand.
It needed no new node in the IR.
These are still open.

1. **A scan that stitches column blocks.**
   The tables assume `E` has one row per (row, column block).
   In the full-width order it has one row per row, because the column block is a nested variable too.

## Found while lowering Canary 2

Canary 2 is written out at `docs/topics/walkthroughs.html#canary-2-continuous-vds-exon-coverage-gt`, by hand.
It needed no new node, and the rules for sharing a relation, stopping a gather and counting joins held.
These are open, and the page takes the first choice named in each.

Forms with no row in the tables on `docs/modules/lower.html`:

1. **Two optional inputs in different sparse layouts.**
   The page avoids this by writing dense calls as two branches (`docs/modules/frames.html#branches`), which the Hail 2 layer emits for `to_dense_mt`.
   A user who writes the same choice as one `if_else` still needs a full outer join between a sparse and a run layout, which is not built; the fallback makes each input dense first.
   To decide: whether a pass turns such an `if_else` into branches.
2. **A weight over two kept dimensions.**
   `near(v, w)` has to become a list of block pairs and a mask on the tiles.
   `schedule` can only do that if it knows `near` is a band in the dimension's order.

Questions for the notation and the passes before `lower`:

3. **The grid of a result.**
   Strips have different heights after a filter (`docs/modules/storage.html#small-strips`).
   How a result is numbered and cut to the regular grid of a Hail 2 BlockMatrix is not decided.

## Found while lowering Canary 3

Canary 3 is written out at `docs/topics/walkthroughs.html#canary-3-structural-2d-transforms`, by hand.
It needed one new dimension constructor, Sort (`docs/modules/frames.html#sort-is-a-constructor`), and no other new node.
The page takes the first choice named in each.

A question for the passes before `lower`:

1. **Repeated sample ids.**
   In Hail 2 `trio_matrix` silently uses the last sample with an id, and `concordance` refuses repeated ids.
   A Lookup points at all of them.

## Found while writing down missing rows

The left join after an aggregate, the flag for a missing row, and padding a result that no row reached are on `docs/modules/lower.html#missing-rows`.
Only the first two were run, on single columns.

1. **Lists under the left join.**
   Build the end of Canary 2 (a).
2. **Order through the left join.**
   Check that a left join from a sorted frame keeps its order and adds no exchange when both sides have the same split points.

## Found while writing the statistical methods

Six methods are written out at `docs/topics/statistical-methods.html`.
They needed no new node, and were not lowered row by row through the tables on `docs/modules/lower.html`.

1. **Range partitions through a join.**
   SKAT needs no exchange if partitions by range of gene survive the join of the sorted rows with their entries (`docs/modules/schedule.html#cut-between-groups`).
   To check in a plan on 56.0.0.

## The fallback

Fewer, more specific nodes, down to the previous design at the git tag `whole-dataset-nodes` (`docs/modules/frames.html#frames-first`).

## Done when

Each step has either a written result on the pages or a recorded reason the frame IR needs changing.
