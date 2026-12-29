# Leave no choice to `lower`

## The problem

`lower` should make each plan from a statement and the headers of the frames it reads (`docs/modules/lower.html#function-of-the-ir-alone`).
In three places it uses more than that.

1. **The size of a batch.**
   A step whose rows hold long lists runs with fewer rows in a batch.
   `width` in `crates/exec/src/lower.rs` goes through all the frames that the step is made from, and takes the longest list it finds.
   For calls and reference blocks that is the average length in the stored files.
   So this is a choice from the whole action and from statistics, and the text does not show it.
2. **The length of a list that is padded.**
   Where a row may be missing, its lists read as lists of their fill, and `lower` has to know how long those are.
   It looks the dimension up in a table that every small frame adds to when it is lowered.
   So the plan of a statement can depend on a frame that it does not read.
3. **A frame with several readers.**
   `lower` computes it again for each, as it does `V1` in `sample_qc`.
   Whether to do that, to store it, or to compute the readers in one pass depends on who the readers are and on sizes.
   `schedule` can write `@materialize`; the marks for the other two are designed (`docs/topics/notation.html#marks`) and not built.

## Steps

1. Build `@recompute` and `@one_pass` in the text, and let `schedule` write one of the three marks on every frame with several readers.
   One without a mark is then an error.
2. Have a statement that pads a list name what lists the dimension, with the `for … in` that a statement has for a variable it does not read.
   `schedule` adds it, and `lower` drops its table.
3. Let `schedule` choose the size of a batch and write it as a mark on the frame that the step computes, next to `cut by` and `in 6 tasks`.
   Check first whether DataFusion can adapt it at run time, which would be better than a mark: today it is one setting of a session.
4. Test that lowering is local: lower each statement with its inputs replaced by scans that have the same headers, and compare the plan with the one it has inside the action.

## Done when

- `lower` has no access to `Source::length`, to the frames behind an input, or to a table that other statements fill.
- The law of step 4 is in the suite, and fails if one of the three is put back.
- `docs/modules/lower.html#risks` has no exceptions left.
