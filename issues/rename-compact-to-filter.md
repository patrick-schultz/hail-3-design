# Rename `compact` to `filter`

## The problem

The constructor that keeps some of a dimension's coordinates is called `compact`, which Hail developers do not know as a word for this.
They know `filter`.

## Steps

1. Rename it in the code: `compact`, `Compact` and what is named after them, about 100 places in 18 files.
   `filter` is also a method of `hail2` and of DataFusion's plans, so read each use: the constructor makes a new dimension, and those do not.
   What is printed changes with it, and so do the tests that compare printed text.
2. Rename it on the pages, about 70 places in 13 of them, with the glossary entry and the anchors that contain it.
   The entry says what a filter of the IR is next to a filter in a DataFusion plan, which stays `σ`.
3. Rename it in the other issues.

Nothing else changes in this issue, so that the diff can be read quickly.

## Done when

`compact` no longer appears in the code, on the pages outside `docs/background/`, or in the issues, and all tests and checks pass.
