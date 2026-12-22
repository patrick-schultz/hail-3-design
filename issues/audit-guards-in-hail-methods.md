# Audit guards in Hail's Python methods

## The problem

Only conditionals are guards (`docs/modules/expr.html#errors`).
Hail's own Python methods were written for Hail 2, where a filter, `hl.agg.filter`, or the left side of `&` usually prevents an error in what follows.
A method that relies on one of these may raise on data where it should not.

## To do

1. List the expressions in `hail/python/hail` that can raise: `or_error`, `//` and `%` on integers, parses, `dict[key]`, and indexing other than into an array.
2. For each, find what prevents the error. If it is not a conditional, record the method.
3. Rewrite those with an explicit conditional.
4. For array indexing, find the methods that rely on the error itself, since an index out of bounds is now missing (`docs/modules/functions.html#index-out-of-bounds`).
5. Say how common step 2 was. It is evidence for how much users' pipelines depend on filters as guards.

## Done when

Every method found in step 2 has a rewrite, or a note that it waits for `issues/error-values.md`, and the counts are recorded in that issue.
