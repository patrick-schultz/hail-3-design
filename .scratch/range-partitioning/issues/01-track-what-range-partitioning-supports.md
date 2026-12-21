# Track what DataFusion's range partitioning supports

Status: needs-triage

## The question

The design relies on range partitioning to join two inputs sorted by locus without a shuffle.
How much of that does DataFusion support today, and what do we do about the rest?

## Where the design depends on it

- `docs/topics/physical-planning.html` says `Partitioning::Range` satisfies `Distribution::KeyPartitioned`, and adds a rule of our own, range co-partition alignment, that re-splits one scan's file ranges to match the other's split points.
- The task shapes declare a scan's sort order and range partitioning so that DataFusion inserts no unnecessary exchange.

## What we know

From a reading of the DataFusion 55.2.0 source (not from running queries):

- `Partitioning::Range` exists and satisfies a key-partitioned requirement.
- Two Range inputs count as co-partitioned only when their split points are equal. Otherwise both are hash-repartitioned.
- The source marks optimizer and execution support for Range as intentionally not implemented yet (`datafusion-physical-expr/partitioning.rs:200-202`).

The latest release is 56.0.0. A re-check against it is under way.

## What to find out

- On the latest release, with a custom scan that declares Range partitioning on both inputs of a join and equal split points: does the plan avoid a repartition? Check by building the plan, not by reading.
- Which operators preserve Range partitioning and which drop it.
- Whether upstream has an issue or a plan for finishing Range support, and whether our alignment rule belongs upstream.

## If it does not hold

The fallback is local to `df_ext`: our own physical rule that recognises two aligned range-partitioned inputs and plans the join per partition.
Say on the physical-planning page that this is a decision DataFusion could not make for us, and list it with the other exceptions.

## Done when

- The physical-planning page states what was verified, on which release, and how.
- Each new DataFusion release is checked for changes here, until Range support is complete or we no longer need it.
