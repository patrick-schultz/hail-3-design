# Close the decision on unique keys

## The problem

`docs/modules/frames.html#lookup-into-unique-keys` leans toward a Lookup that only ever needs a unique key.
It waits for one check.

## Steps

1. Plan a lookup in a table that repeats its key, as a Group with the aggregator `first` and a Lookup in the groups.
   Check that the table is read once, and is neither sorted nor exchanged, if it is stored by its key.
2. Rewrite the block as a decision, with what would reverse it.

## Done when

The block is not open, or says what it still waits for.
