# Print and parse scheduled frames in the new notation

Blocked by: `issues/print-and-parse-unscheduled-frames.md`

## The problem

`lower` depends on the scheduled frames alone (`docs/modules/lower.html#function-of-the-ir-alone`), and a person should be able to follow it from the printout.
Today the printout leaves out things that change the plan, such as the keys that a scan is cut at, or has them in comments.

The format is in `issues/write-pages-in-the-new-notation.md`, under "Target text format".
This issue covers section 6 and what sections 1 to 5 mark as scheduled.

## What the format does not say yet

The matrix product added forms that need a notation, to be agreed first:

- the number of a block, which a statement can compare: `i[cb] <= i[cb2]`;
- the frame over the numbers of the blocks, which the prototype prints as `blocks of col`;
- the rows and columns of a stored tile, printed as `# materialize as tiles of 256 by 4096`;
- the number of tasks of a small product, printed as `# in 2 tasks`.

## Steps

1. Agree on the forms above, and add them to the format.
2. Print and parse together, one pipeline after another: full-width rows, lookups and groups, dense calls from strips, and matrix products.
3. Go through what `lower` reads of a scheduled frame, and check that each item is printed, or follows from the schemas of the stored datasets.

## Done when

- On generated scheduled actions, printing, parsing and printing again gives the same text.
- The parsed action lowers to the same DataFusion plan. This test is in `crates/exec`.
- Leaving a cut out of the printout once makes a test fail.
- No comment in a printout says something that changes the plan.
