# Extend the algebra to missing values, weights and continuous dimensions

## The question

`docs/topics/algebra.html` describes fields, index fields and aggregators for discrete dimensions and plain aggregators, and says which laws hold when an index field or a value may be `NA`.
It does not say what `NA` is, and the IR also has weights and continuous dimensions.
Can one model cover them, and does it change any rule we have?

## Missing values

The candidate is a model with two levels.
It was worked out on paper, and only its small identities and the six laws were checked.

- **A field's values form a pointed set:** the values of its type, and `NA` as the base point.
  The only scalars that act on them are 1, which changes nothing, and 0, which gives `NA`.
  They multiply, and `1 + 1` is undefined: two values cannot land on one cell unless an aggregator says how to combine them.
  A function strict in an argument is one that sends the base point of that argument to the base point.
- **An aggregator's states form a commutative monoid,** on which the natural numbers act, and for some aggregators the integers or the reals.
  An aggregator is a map from the first level to the second that sends `NA` to the identity.
  One that sees `NA` is such a map after the value is wrapped (`docs/topics/why-frames.html#na-as-a-value`).
  Such maps are the same as linear maps out of the bags of values, which is how SDQL's model comes back once we aggregate.
  [Provenance for Aggregate Queries](https://arxiv.org/abs/1101.1110) has a related construction.
- **Taking an aggregator's result leads back to the first level, and need not keep the base point:** the result of the identity is `NA` for `max` and 0 for `sum`.
  Every condition that base change and factoring need comes from this (`docs/topics/algebra.html#empty-is-not-na`).
  On states they need none: reading a state where the index is `NA` gives the identity, and a factor that is `NA` acts as 0.
- **An index field is a matrix of 0 and 1** with at most one 1 in each row.
  Never `NA` means exactly one in each row, one-to-one at most one in each column, and onto at least one in each column.
- **`coalesce`, `is_missing` and `struct` do not keep the base point,** so they need the dimension, to know which absent coordinates to visit.

The model describes commutative aggregators.
For one that depends on order, bags become lists, and what survives has to be worked out.

1. Say how three things relate: a value that is `NA`, a value a weight of 0 keeps from being sent, and a cell nothing reaches.
   In the model the first two are the same, unless the value was wrapped, and the last is the identity of the aggregator's state (`docs/topics/continuous-dimensions.html#lines`).
2. Derive `combine::decide` from it (`crates/core/src/combine.rs`).
   An input is required if the body gives its zero wherever that input is zero, and the inputs are optional if it does so only where all of them are.
   "Strict in this argument" and "0 annihilates `*`" should be one rule about two different zeros: `NA` always, and 0 where the other argument is required (`docs/topics/why-layouts.html#required-fields`).
3. A filter moved in front of a write without an aggregator can remove a conflict, so distributivity holds in one direction only.
   Say whether a rewrite we have uses the other.

## Weights

4. State the scaling laws (`docs/modules/aggregators.html#design-detail`) as an action of the weights on the aggregator's state, with 0 and 1 the only ones that also act on a field, and say which of the six laws need it.
5. A keep mask as a weight, and a Filter by the same mask, give the same reduction. Derive the rules on `docs/modules/restrict.html#weights-as-restrictions` from that.

## Continuous dimensions

6. Say what a push along a map between continuous dimensions, or from a continuous to a discrete one, needs from the measure, and which laws survive.
7. Decide whether a sum over a discrete dimension is the same form with the counting measure (`docs/topics/prior-art.html#worth-a-second-look`).

## Done when

The algebra page covers the three, with the condition for each law, and each law is tested on random cases that include them; or the page says why one of them stays outside.
