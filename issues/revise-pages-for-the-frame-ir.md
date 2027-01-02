# Revise the remaining pages for the frame IR

Four pages were written when a dataset was a Table or a MatrixTable with entry field groups, and the passes were dataset nodes with a demand pass.
This is the one list of them: what on each page still stands, how to read it until it is revised, and what the revision waits on.

## `docs/modules/aggregators.html`

- Partly revised. The table of how each combinator rewrites the group index, its figure, and the per-layout table still speak of entry field groups and of `V`, `Ref` and `Called`; read those as frames stored in the named layouts.

## `docs/topics/walkthroughs.html`

- The three canaries are revised. This is about the scorecard.
- Stands: the ratings, except where a canary found otherwise.
- Superseded: explanations told as entry field groups, `blocks()` and dataset nodes.

## `docs/topics/build-inventory.html`

- Stands: tiers 0, 2 and 3.
- Superseded: the tier 1 rows, which describe the previous design's dataset nodes and demand pass. The current tier 1 modules are at `docs/topics/code-structure.html#modules`.
- The alternatives considered predate the frame IR; the alternative it replaced is at `docs/topics/why-frames.html#frames-first`.

## `docs/topics/optimizations.html`

- Stands: the ideas.
- Read "the demand pass" as `restrict` or `schedule`, and a rewrite of dataset nodes as a pass over frames. Choosing boxes for a whole pipeline, in Opt 7, belongs to `schedule`.
- Read a join of `E` with a small `K` as a value in the plan (`docs/modules/lower.html#small-frames-are-values`).
- To do: re-check each optimization against the passes. Rename them in the same revision (`issues/name-the-optimizations.md`).

## Done when

Every page above is told in the frame IR's terms. Remove a page's section here when it is revised, and delete the file with the last one.
