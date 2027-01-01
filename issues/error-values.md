# Add error values before the first release to users

Decides: `docs/modules/expr.html#error-value-form`, `docs/modules/expr.html#integer-overflow`

## The problem

In the first version only conditionals are guards, so a pipeline that filters and then uses an expression that can raise may fail depending on the plan and the data.
The plan is to carry failures as values, so that filters and logical connectives can be guards without limiting the optimizer.
The design is sketched at `docs/modules/expr.html#error-values`.
This has to be done before the rest of the functions, aggregators and methods are added, since it changes every one that can raise, and so before Hail 3 is released to users.
It does not block proving the core design in the prototype (`issues/epic-core-design.md`).

## Steps

1. Choose how an error value is stored. Check what DataFusion's latest release supports for a struct, an Arrow Union and a Variant: which kernels, joins, sorts, exchanges and Parquet accept each.
2. Write the rule for each construct: function application, conditionals, `&` and `|`, a filter, a join key, a sort key, a group key, each aggregator, a list of entries with a mask.
3. Write the rule for when to raise at once and when to carry the failure.
4. Say what the error message holds and what has to be carried for it.
5. List the functions that end the query on an error, and give each a form that does not.
6. Measure the cost on an entry map and on an aggregation, with and without failures carried.
7. Settle the list of guards. Filters, `hl.agg.filter`, `&` and `|` are expected to be on it, joins and `head` not.
8. Look again at `docs/modules/functions.html#index-out-of-bounds`, since raising would be safe after a filter.
9. Decide what integer overflow does. An error is the likely answer, and makes all integer arithmetic able to raise, so steps 2, 3 and 7 have to hold for it.
   Measure the checks in the loops of the aggregators and in DataFusion's `BinaryExpr`, and try a 128-bit state for `sum`.

## Done when

The design is on `docs/modules/expr.html` in place of the sketch, the pages of the modules it touches say what they do with a failure, and the new list of guards replaces the one in `docs/modules/expr.html#error-contract`.
