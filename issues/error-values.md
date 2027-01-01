# Build failures, and settle what is left of their design

Decides: `docs/modules/expr.html#integer-overflow`

## The problem

`docs/modules/expr.html#errors` says what fails and `docs/modules/expr.html#error-values` how a failure is carried, and none of it is built.
In the prototype a function that fails ends the query, and only a conditional prevents it.
This has to be done before the rest of the functions, aggregators and methods are added, since it changes every one that can fail, and so before Hail 3 is released to users.
It does not block proving the core design in the prototype (`issues/epic-core-design.md`).

## To settle

1. Decide what integer overflow does, and the same for a conversion to a smaller integer.
   Measure the checks on the entry pipelines of `benchmarks/hail2`, where the numbers so far are from loops and small queries.
2. Say what the message holds: the line of the script, the inputs, the row and column.
   It is made where a failure leaves the statement, and an entry field carries only Booleans, so say what is found again after the query has failed.

## To build

1. In `model`: failures as values, by the table of what fails, and the comparison with an engine without its exception.
2. In `functions`: a check beside each function that can fail (`docs/modules/functions.html#functions-that-fail`), and the suite that no function ends a query.
3. In `expr`: the two expressions of `translate`.
4. In `df_ext`: `Raise`. In `lower`: filters that keep what failed, and `Raise` above each statement that can fail.
5. In `schedule` and `lower`: `carry`, and the columns for it.
6. In `aggregators`: failures beside an aggregate, and a wide state for `sum` if overflow fails.

## Done when

The prototype fails exactly where the model does on generated actions with expressions that can fail, and the overflow decision is closed.
