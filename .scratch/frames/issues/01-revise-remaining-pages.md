# Revise the remaining pages for the frame IR

Status: needs-triage

Six pages carry a "Not yet revised for the frame IR" note at the top, each saying what is superseded:

- `docs/modules/layout.html`: entry field groups become stored frames; presence and total groups become fills. Depends on the open decision `layouts-on-frame-types`.
- `docs/modules/primitives.html`: re-check each primitive against the forms on `docs/modules/lower.html#forms-and-plans`. Depends on the open decision `schedule.html#kernel-vocabulary`.
- `docs/topics/run-groups.html`: restate as how fields on a continuous dimension lower; drop the MatrixTable type rules.
- `docs/topics/walkthroughs.html`: retell each pipeline as frames, `restrict`, `order`, `lower`. This is step 1 of the `lower` confidence issue.
- `docs/topics/build-inventory.html`: tier 1 rows.
- `docs/topics/optimizations.html`: each Opt against the passes.

`docs/modules/aggregators.html` is partly revised: the combinator mechanics and the per-layout table still use the old names.

Done when no page carries the note.
