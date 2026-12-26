# Extend the algebra to missing values, weights and continuous dimensions

Decides: `docs/modules/frames.html#na-never-contributes`

## The question

`docs/topics/algebra.html` describes fields, index fields and aggregators for discrete dimensions, total maps and plain aggregators.
The IR also has missing values, weights and continuous dimensions.
Can one model cover them, and does it change any rule we have?

## Missing values

The candidate is a model with two levels.
It was worked out on paper, and only its small identities were checked.

- **A field's values form a pointed set:** the values of its type, and `NA` as the base point.
  The only scalars that act on them are 1, which changes nothing, and 0, which gives `NA`.
  They multiply, and `1 + 1` is undefined: two values cannot land on one cell unless an aggregator says how to combine them.
  A function strict in an argument is one that sends the base point of that argument to the base point.
- **An aggregator's states form a commutative monoid,** on which the natural numbers act, and for some aggregators the integers or the reals.
  An aggregator is a map from the first level to the second that sends `NA` to the identity.
  Such maps are the same as linear maps out of the bags of values, which is how SDQL's model comes back once we aggregate.
  [Provenance for Aggregate Queries](https://arxiv.org/abs/1101.1110) has a related construction.
- **An index field is a matrix of 0 and 1** with at most one 1 in each row.
  Never `NA` means exactly one in each row, one-to-one at most one in each column, and onto at least one in each column.
- **`coalesce`, `is_missing` and `struct` do not keep the base point,** so they need the dimension, to know which absent coordinates to visit.

The model describes commutative aggregators.
For one that depends on order, bags become lists, and what survives has to be worked out.

1. Test the six laws on random index fields that may be `NA`, and say what each law then needs.
   This is the step most likely to break the model.
2. Say how three things relate: a value that is `NA`, a value a weight of 0 keeps from being sent, and a cell nothing reaches.
   In the model the first two are the same, unless the value was wrapped, and the last is the identity of the aggregator's state (`docs/modules/frames.html#branches`).
3. Derive `combine::decide` from it (`docs/modules/combine.html#design-detail`).
   An input is required if the body gives its zero wherever that input is zero, and the inputs are optional if it does so only where all of them are.
   "Strict in this argument" and "`0.0` annihilates `*`" should be one rule about two different zeros.
4. A filter moved in front of a write without an aggregator can remove a conflict, so distributivity holds in one direction only.
   Say whether a rewrite we have uses the other.

### Whether `NA` ever contributes

In the model, an aggregator or a Group that sees `NA` is the exception, and wrapping the value in a struct is how to ask for it.
On five rows, with `x` = 3, NA, NA, 5, 5 and `k` = a, NA, a, NA, NA, Hail 2 (0.2.139) and the wrapped forms gave the same.
The last column is what the rule gives with no wrapper:

| | Hail 2, and wrapped | Under the rule, not wrapped |
| --- | --- | --- |
| `collect(x)` | `[3, NA, NA, 5, 5]` | `[3, 5, 5]` |
| `take(x, 2)` | `[3, NA]` | `[3, 5]` |
| `collect_as_set(x)` | `{3, 5, NA}` | `{3, 5}` |
| `counter(x)` | `{3: 1, 5: 2, NA: 2}` | `{3: 1, 5: 2}` |
| `agg.group_by(k, count())` | `{a: 2, NA: 3}` | `{a: 2}` |

5. Find every place that relies on an aggregator or a Group seeing `NA`.
   Known: `first` in a densify (`docs/modules/frames.html#branches`, `docs/modules/aggregators.html`), `first` in a lookup by a repeated key (`docs/modules/frames.html#lookup-into-unique-keys`), and the Lookup into groups on `docs/modules/restrict.html`.
6. Check that a wrapped form lowers without building a struct: `group(T, {k})` to a plain `GROUP BY k`, and `group(T, k)` to the same after `k IS NOT NULL`.
   Say how `lower` recognizes it, so that it stays mechanical.
7. Say how Group's result is keyed by `k` when the group is by `{k}`, and that order and uniqueness survive the unwrapping.
8. Write the plans of a few Hail 2 pipelines both ways, and see whether the wrappers make them hard to read.
   If so, consider a short spelling such as `some(x)`.
9. Decide. If the rule is adopted, change Group, Lookup, `first` and `collect` on `docs/modules/frames.html`, the aggregators that see `NA` on `docs/modules/aggregators.html`, the rule for reductions in `docs/modules/combine.html#design-detail`, and the prototype, and have the Hail 2 layer wrap (`docs/modules/hail2.html#missing-keys`).
   Add the comparison above to the tests against Hail 2.

## Weights

10. State the scaling laws (`docs/modules/aggregators.html#design-detail`) as an action of the weights on the aggregator's state, with 0 and 1 the only ones that also act on a field, and say which of the six laws need it.
11. A keep mask as a weight, and a Compact by the same mask, give the same reduction. Derive the rules on `docs/modules/restrict.html#weights-as-restrictions` from that.

## Continuous dimensions

12. Say what a push along a map between continuous dimensions, or from a continuous to a discrete one, needs from the measure, and which laws survive.
13. Decide whether a sum over a discrete dimension is the same form with the counting measure (`docs/topics/prior-art.html#worth-a-second-look`).

## Done when

The algebra page covers the three, with the condition for each law, and each law is tested on random cases that include them; or the page says why one of them stays outside.
`docs/modules/frames.html#na-never-contributes` is closed.
