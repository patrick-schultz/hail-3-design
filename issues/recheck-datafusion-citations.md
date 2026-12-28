# Re-check DataFusion citations against release 56.1

## The problem

Citations of the form `(checked: file.rs:NNN)` on the pages were made against DataFusion 55.2.0.
The prototype builds on 56.0.0, and the latest release is 56.1.0.
The statements on `docs/topics/datafusion-delegation.html` come from a research agent reading the source of 55.2.0 and the changes in 56.0.0; the citations were not re-read, and only the rows marked "(run)" were confirmed by a plan.

## To do

1. Move the prototype to 56.1.0, list every `(checked` on the pages, and re-read each against its source. Update the line numbers and say which release.
2. Confirm each row of the two tables on the delegation page that is not marked "(run)", by running a small plan and reading `EXPLAIN`.
3. Evaluate the leads noted there and not investigated: nested pruning through `placement()` and `try_swapping_with_projection`, `AsOfJoin` for the interval match, the run-time filter from a hash join's build side, and the four new hooks in 56.
4. Find out how a scan can take a value computed by an earlier plan, which a folded gather needs (`docs/modules/lower.html#risks`). In an expression a scalar subquery does it. Check a scan's list of columns, and a plan whose tasks run in other processes.
5. Find out what else DataFusion stops doing for a function declared volatile (`docs/modules/lower.html#kernels-under-filters`). Seen so far: filters stay above it, stored filters still reach the scan, and unused results are still pruned.
6. Check whether [apache/datafusion#24372](https://github.com/apache/datafusion/issues/24372) is fixed, and if so delete the rule that works around it (`docs/modules/df_ext.html#risks`).
7. Check whether the release has the fix of [apache/datafusion#25052](https://github.com/apache/datafusion/issues/25052), and if so allow a Join whose keys repeat on both sides (`docs/topics/physical-planning.html#order-after-a-join`). 56.1.0 does not.

## Done when

Every `(checked` citation names a line in the 56.1.0 source, every row of the two tables on `docs/topics/datafusion-delegation.html` is confirmed by a plan or corrected, and each lead is either adopted on a page or dropped with a reason there.
