# Align the inputs of a statement in one module

Decides: `docs/modules/primitives.html#ten-primitives`

## The problem

The design has ten primitives, each implemented once per kind of level, so that a new layout does not change `lower`.
The prototype has not needed them. It lowers most statements in three steps:

1. **Align:** join the inputs, and make the lists that are read at the same variable line up.
2. **Compute:** map or aggregate over the aligned lists.
3. **Lay out:** write rows, lists or groups, as the brackets on the left say.

Only the first depends on how the inputs are stored, apart from tiles, whose `dot` works on whole ones.
So a new layout needs a new way to align, and not ten new functions.
In the prototype that step is spread over `crates/exec/src/lower.rs` (`aligned`, `along_sparse`, `numbered`, `read`, `of_joined`), and runs that meet runs do not go through it (`met`).

## The design to write down

**The module `align`** takes a statement and the headers of its inputs.
It returns the joined rows, and for each input the places that line up.
Taking the values at those places is a separate step, so that a later kernel can read them where they are.

**One cursor for each kind of list, and one way to combine them.**
A cursor is over the sorted coordinates of a list, and can seek, as in indexed streams (`docs/topics/prior-art.html`).
Two things differ from the papers:

- Combining cursors gives the matching places of each list, and not a result, so that computing stays on plain vectors.
- A step covers a stretch `[lo, hi)`, and two cursors meet on `[max lo, min hi)`.
  A call is a stretch of length one, so calls and runs are one case.
  This is our own extension, so it needs a law of its own.

| | Full list | Only some places | Runs |
| --- | --- | --- | --- |
| **Full list** | nothing to do | `places_of`, or the place itself | not built |
| **Only some places** | | not built | not built |
| **Runs** | | | `intersect` |

The kernels that exist are then fast paths of this one definition.
The general kernel is built when a pipeline first needs a pair that has none, and not in this issue.

## Steps

1. Move the align step out of `lower.rs` into `align`, for the plans that share it. The plans stay the same.
2. See whether `met` can get its places from `align` too. If not, say on the page why it is a plan of its own.
3. Give what is left in `crates/exec/src/primitives.rs` a name that says what it holds.
4. Replace `docs/modules/primitives.html` with a page for `align`, with the three steps, the table and the decision.
   Put the definition of a cursor on `docs/modules/fibers.html`, which holds the kernels, and make it agree with `docs/modules/combine.html#aligning-nested`.
5. Close the decision: `align` handles layouts, and a kernel for one encoding is a later optimization (`docs/topics/optimizations.html#opt-4`).
   What would reverse it is a layout that needs its own version of the compute step.
6. Say where the other primitives went: `schedule` writes fills and conversions, scans and sinks are in `storage`, and concatenation is a statement with several branches.
   Update what refers to the ten: `docs/glossary.html#primitive`, `docs/modules/layout.html`, `docs/modules/lower.html`, `docs/modules/aggregators.html`, `docs/topics/risks.html`, `docs/topics/build-inventory.html`, `docs/topics/code-structure.html`, and the entry on indexed streams in `docs/topics/prior-art.html`.

## Done when

- `lower.rs` asks `align` how its inputs line up, and has no case for sparse lists in what it computes.
- The plans in `crates/exec/src/tests/plans` are unchanged.
- The decision is closed, and no page speaks of ten primitives.
