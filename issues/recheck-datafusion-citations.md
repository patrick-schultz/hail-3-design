# Re-check DataFusion citations against release 56

## The problem

Citations of the form `(checked: file.rs:NNN)` on the pages were made against DataFusion 55.2.0.
The latest release is 56.0.0.
The statements on `docs/topics/datafusion-delegation.html` come from a research agent reading the source of 55.2.0 and the changes in 56.0.0; no query was run and the citations were not re-read.

## To do

1. List every `(checked` on the pages and re-read each against the 56.0.0 source. Update the line numbers and say which release.
2. For each row of the two tables on the delegation page, confirm it by running a small plan and reading `EXPLAIN`, starting with the rows our design leans on: filter pushdown through our logical nodes, join elimination from declared uniqueness, range co-partitioning.
3. Evaluate the leads noted there and not investigated: nested pruning through `placement()` and `try_swapping_with_projection`, `AsOfJoin` for the interval match, the run-time filter from a hash join's build side, and the four new hooks in 56.
4. Confirm or correct the claim made from memory that a window with no partition key runs in one partition.
5. Check that no rule removes a self-join on a unique key, which `docs/modules/schedule.html#merge-frames` assumes.
6. Find out how a scan can take a value computed by an earlier plan, which a folded gather needs (`docs/modules/lower.html#risks`).

7. Confirm by running plans that nothing moves an expression out of a `CASE` branch, including inside a lambda, and that `coalesce` evaluates a later argument only where the earlier ones are null (`docs/modules/expr.html#errors`).

## Done when

Every `(checked` citation names a line in the 56.0.0 source, every row of the two tables on `docs/topics/datafusion-delegation.html` is confirmed by a plan or corrected, and each lead is either adopted on a page or dropped with a reason there.
