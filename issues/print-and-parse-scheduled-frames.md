# Print and parse scheduled frames in the new notation

## The problem

`lower` depends on the scheduled frames alone (`docs/modules/lower.html#function-of-the-ir-alone`), and a person should be able to follow it from the printout.
Today the printout leaves out things that change the plan, such as the keys that a scan is cut at, or has them in comments.

The format is in `issues/write-pages-in-the-new-notation.md`, under "Target text format".
This issue covers section 6 and what sections 1 to 5 mark as scheduled.

## Steps

1. Print and parse together, one pipeline after another: full-width rows, lookups and groups, dense calls from strips, and matrix products.
2. Go through what `lower` reads of a scheduled frame, and check that each item is printed, or follows from the schemas of the stored datasets.

## Done when

- On generated scheduled actions, printing, parsing and printing again gives the same text.
- The parsed action lowers to the same DataFusion plan. This test is in `crates/exec`.
- Leaving a cut out of the printout once makes a test fail.
- No comment in a printout says something that changes the plan.
