# Design random numbers, starting from Hail 2

Decides: `docs/modules/functions.html#random-numbers`

## The question

A frame may be computed more than once and in different tasks (`docs/modules/schedule.html#several-readers`), and every computation has to give the same random values.
A value should also not depend on how the data was cut into tasks.
The IR promises nothing about the value of a coordinate (`docs/modules/frames.html#coordinates-are-opaque`), so nothing yet says what a random value is tied to.

## What Hail 2 does

From reading the source, not run:

- A read can add an id to each row, a pair of integers (`TableIR.scala:570`), and does so only when something downstream is random.
- Each relational node says how the ids of its result follow from those of its inputs (`_handle_randomness` in `table_ir.py`): a join pairs them, a union keeps them.
- `hl.rand_*` is a function of a state, which is split by the id of the row and by a number for the place in the script (`functions.py:123`).

## Steps

1. Read the whole of Hail 2's design, including columns, entries, aggregations and scans, and write down what it promises to users.
2. Decide what a read supplies as an id, and whether it may change when a dataset is written again or joined strips move its rows.
3. Say what each dimension constructor does to ids (`docs/modules/frames.html#lookup-and-join`), and whether index fields already give the answer.
4. Decide whether a random function is then pure, so that `docs/modules/combine.html` and `docs/modules/frames.html#same-dimension` need no rule for impure ones.
5. Write out `sample_rows`, `hl.shuffle`, `balding_nichols_model` and the random start of PCA (`docs/topics/statistical-methods.html#pca`).

## Done when

The decision is on the page it concerns, and the frames, functions and combine pages agree with it.
