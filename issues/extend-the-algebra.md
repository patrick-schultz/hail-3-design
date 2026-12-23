# Extend the algebra to missing values, weights and continuous dimensions

## The question

`docs/topics/algebra.html` describes fields, index fields and aggregators for discrete dimensions, total maps and plain aggregators.
The IR also has missing values, weights and continuous dimensions.
Can one model cover them, and does it change any rule we have?

## Missing values

1. An index field that can be `NA` is a map on part of its dimension, which is itself a span. Check that the six laws hold for such maps, and what one-to-one and onto then mean.
2. Say how three things relate: a value that is `NA`, a value a weight of 0 keeps from being sent, and a cell nothing reaches. With an aggregator the last reads as its empty result, and without one as `NA` (`docs/modules/frames.html#branches`).
3. Place strict functions and fills in the picture (`docs/modules/combine.html#design-detail`).

## Weights

4. State the scaling laws (`docs/modules/aggregators.html#design-detail`) as an action of the weights on the aggregator's state, and say which of the six laws need it.
5. A keep mask as a weight, and a Compact by the same mask, give the same reduction. Derive the rules on `docs/modules/restrict.html#weights-as-restrictions` from that.

## Continuous dimensions

6. Say what a push along a map between continuous dimensions, or from a continuous to a discrete one, needs from the measure, and which laws survive.
7. Decide whether a sum over a discrete dimension is the same form with the counting measure (`docs/topics/prior-art.html#worth-a-second-look`).

## Done when

The algebra page covers the three, with the condition for each law, and each law is tested on random cases that include them; or the page says why one of them stays outside.
