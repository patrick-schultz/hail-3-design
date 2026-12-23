# Revise the remaining pages for the frame IR

Seven pages were written when a dataset was a Table or a MatrixTable with entry field groups, and the passes were dataset nodes with a demand pass.
This is the one list of them: what on each page still stands, how to read it until it is revised, and what the revision waits on.

## `docs/modules/layout.html`

- Stands: the layout descriptor, levels, formats, placements, conversions and schema conventions.
- Read "entry field group" as a stored frame (`docs/modules/frames.html#dimensions-and-fields`).
- Superseded: presence, the presence group, and total groups. Fields are total (`docs/modules/frames.html#fields-are-total`), so a layout either stores every coordinate or has a fill (`docs/modules/combine.html#design-detail`).
- Waits on: `docs/modules/layout.html#layouts-on-frame-types`.

## `docs/modules/primitives.html`

- Stands: the ten primitives. `lower` still reaches stored fields only through them (`docs/modules/lower.html#forms-and-plans`).
- Read a group as a stored frame and a presence marker as a fill.
- To do: re-check which statement form calls which primitive, primitive by primitive.
- Waits on: `docs/modules/schedule.html#kernel-vocabulary`.

## `docs/modules/aggregators.html`

- Partly revised. The combinator mechanics and the per-layout table in the design detail still speak of entry field groups and of `V`, `Ref` and `Called`; read those as frames stored in the named layouts.

## `docs/topics/run-groups.html`

- Stands: the account of how fields on a continuous dimension lower: the `searchsorted` change of coordinates, `runs(A)`, clipping, and measures as weights.
- The model is now on `docs/topics/continuous-dimensions.html`: reference data is fields on a continuous dimension, not a group of a MatrixTable.
- Read `filter_intervals` as a Compact of the genome and one of the variants (`docs/topics/continuous-dimensions.html#filtering`), not as a restriction of one row key space.
- Read `Ref` as the fields on `genome`, `Called` as the `covered` field, "sampling at rows" as a gather through `at_locus`, and "presence" as the Boolean fields `present` and `covered`.
- Superseded: the three type rules, by the four rules on the continuous-dimensions page; "no entry", by `NA`; `blocks()` and the per-group filter, which are not operations of the frame IR.

## `docs/topics/walkthroughs.html`

- Canaries 1 and 2 are revised. This is about Canary 3 and the scorecard.
- Stands: the pipelines and the DataFusion plans they end in, as the plans we are aiming for.
- Superseded: the steps in between, told as dataset nodes and entry field groups. In the frame IR they are `restrict`, `schedule` and `lower`.
- The revision is step 1 of `issues/raise-confidence-in-lower.md`.

## `docs/topics/build-inventory.html`

- Stands: tiers 0, 2 and 3.
- Superseded: the tier 1 rows, which describe the previous design's dataset nodes and demand pass. The current tier 1 modules are at `docs/index.html#modules`.
- The alternatives considered predate the frame IR; the alternative it replaced is at `docs/modules/frames.html#frames-first`.

## `docs/topics/optimizations.html`

- Stands: the ideas.
- Read "the demand pass" as `restrict` or `schedule`, and a rewrite of dataset nodes as a pass over frames. Choosing boxes for a whole pipeline, in Opt 7, belongs to `schedule`.
- To do: re-check each optimization against the passes. Rename them in the same revision (`issues/name-the-optimizations.md`).

## Done when

Every page above is told in the frame IR's terms. Remove a page's section here when it is revised, and delete the file with the last one.
