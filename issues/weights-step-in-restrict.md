# Design the weights step in `restrict`

Blocked by: `issues/expression-error-contract.md`, for whether an expression is evaluated where the keep mask is false.

The Hail 2 layer starts by emitting a Compact for every filter, then moves to emitting keep masks as weights (`docs/modules/hail2.html#compacts-first-then-weights`).
`docs/modules/restrict.html#weights-as-restrictions` sketches the three rules `restrict` then needs.
They were worked through on paper for a filter followed by maps, by a reduction over the same dimension or another, and for a predicate that is itself an aggregate.

To do:

1. Write the rules precisely, with keep masks as lists of conjuncts that are field references.
2. Try the cases not yet tried: a filtered looked-up side, `union_cols`, a filter between two reductions over the same dimension.
3. State the suite check: after the pass, no statement of a Hail 2 plan carries a keep mask on a dimension as a weight.
4. Say which Hail 2 methods would keep emitting a Compact if a case cannot be recovered.

## Done when

`docs/modules/restrict.html` states the rules precisely with the cases that were tried, its suite section has the check, and `docs/modules/hail2.html` names any method that keeps emitting a Compact.
