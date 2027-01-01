# Design the weights step in `restrict`

The Hail 2 layer starts by emitting a Filter for every method that filters, then moves to emitting keep masks as weights (`docs/modules/hail2.html#filters-first-then-weights`).
`docs/modules/restrict.html#weights-as-restrictions` sketches the three rules `restrict` then needs.
They were worked through on paper for a filter followed by maps, by a reduction over the same dimension or another, and for a predicate that is itself an aggregate.

An expression may be evaluated where the keep mask is false, since a failure there is dropped (`docs/modules/expr.html#guards`), so the rules need not prevent it.

To do:

1. Write the rules precisely, with keep masks as lists of conjuncts that are field references.
2. Try the cases not yet tried: a filtered looked-up side, `union_cols`, a filter between two reductions over the same dimension, a mask on a continuous dimension that is read only at rows filtered by the same mask (`docs/topics/walkthroughs.html#canary-2-restrict`).
3. State the suite check: after the pass, no statement of a Hail 2 plan carries a keep mask on a dimension as a weight.
4. Say which Hail 2 methods would keep emitting a Filter if a case cannot be recovered.

## Done when

`docs/modules/restrict.html` states the rules precisely with the cases that were tried, its suite section has the check, and `docs/modules/hail2.html` names any method that keeps emitting a Filter.
