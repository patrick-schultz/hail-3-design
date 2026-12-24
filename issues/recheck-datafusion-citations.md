# Re-check DataFusion citations against release 56

Decides: `docs/modules/lower.html#kernels-under-filters`

## The problem

Citations of the form `(checked: file.rs:NNN)` on the pages were made against DataFusion 55.2.0.
The latest release is 56.0.0.
The statements on `docs/topics/datafusion-delegation.html` come from a research agent reading the source of 55.2.0 and the changes in 56.0.0; the citations were not re-read, and only the rows marked "(run)" were confirmed by a plan.

## To do

1. List every `(checked` on the pages and re-read each against the 56.0.0 source. Update the line numbers and say which release.
2. Confirm each row of the two tables on the delegation page that is not marked "(run)", by running a small plan and reading `EXPLAIN`.
3. Evaluate the leads noted there and not investigated: nested pruning through `placement()` and `try_swapping_with_projection`, `AsOfJoin` for the interval match, the run-time filter from a hash join's build side, and the four new hooks in 56.
4. Find out how a scan can take a value computed by an earlier plan, which a folded gather needs (`docs/modules/lower.html#risks`). In an expression a scalar subquery does it. Check a scan's list of columns, and a plan whose tasks run in other processes.
5. Find out what DataFusion stops doing for a function declared volatile (`docs/modules/lower.html#kernels-under-filters`).

## Done when

Every `(checked` citation names a line in the 56.0.0 source, every row of the two tables on `docs/topics/datafusion-delegation.html` is confirmed by a plan or corrected, and each lead is either adopted on a page or dropped with a reason there.
