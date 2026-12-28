# Compare the full-width and the blocked order

## The question

Entries can be read as one row for each variant, or as one row for each variant and block of 4,096 columns (`docs/modules/schedule.html#order-inside-a-box`).
The prototype has only the first, so `schedule` has never had an order to choose.
We do not know at how many samples the second is worth having, or whether it is at all.

The answer comes before the storage format, because the blocked order is the main reason to store dense entries in column blocks (`docs/modules/storage.html#rows-and-entries-in-one-file`).

## Steps

1. On generated data, run the entry steps of Canary 1 with hand-written plans in both orders, at 10,000, 100,000 and 1,000,000 samples.
   At the last, use only as many rows as a run of about a minute allows.
   Its row aggregate is used with the entries again, which the blocked order can do with a join, or with the operator of `docs/topics/optimizations.html#opt-5`. Time both, against a plain loop in each order.
   This tests that page's claim about the cache.
2. Run a statistic per column with boxes of different heights and widths, to see what cutting a dimension costs, in time and in memory for the merge.
3. Write the rule for the choice on `docs/modules/schedule.html#order-inside-a-box`, with the sizes it rests on.
4. If the blocked order is better at sizes we target, build it in `schedule` and `lower`, with the rule.
   If it is not, take it out of the design: the pages on `schedule`, `layout` and `lower`, and Opt 5.

## Done when

- The rule is on the page, with the measurements and the release.
- The prototype makes the choice, or the design has one order.
- `docs/modules/storage.html#rows-and-entries-in-one-file` says what this means for column blocks.
