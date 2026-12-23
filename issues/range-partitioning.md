# Verify what DataFusion's range partitioning supports

Decides: `docs/topics/physical-planning.html#range-alignment-rule`

## The question

The design relies on range partitioning to join two inputs sorted by locus without a shuffle.
How much of that does DataFusion support today, and what do we do about the rest?

## Where the design depends on it

- `docs/topics/physical-planning.html` says `Partitioning::Range` satisfies `Distribution::KeyPartitioned`, and adds a rule of our own, range co-partition alignment, that re-splits one scan's file ranges to match the other's split points.
- A scan declares its sort order and its partitions, one per box (`docs/topics/physical-planning.html#tasks-and-scans`), so that DataFusion inserts no unnecessary exchange.

## What we know

From a reading of the DataFusion 56.0.0 source, diffed against 55.2.0 (not from running queries):

- Range partitioning is implemented in planning and execution. 55.2.0 marked it "intentionally not implemented"; that marker is gone.
- Range satisfies a key-partitioned requirement when its ordering expressions are equivalent to the required keys (`datafusion-physical-expr/partitioning.rs:808-820`).
- Two Range inputs are co-partitioned only with equal split points, key count, sort options and partition count (`datafusion-physical-plan/distribution_requirements.rs:353-380`).
- When two inputs are not co-partitioned, `EnsureRequirements` keeps one as the reference and adapts the other to it (`enforce_distribution.rs:1270-1450`). This overlaps with our range co-partition alignment rule.
- A scan can supply samples as well as split points, and a repartition of a Range input then scales the Range instead of hashing.
- `RepartitionExec` can produce Range. Projection and union preserve it; a projection that drops a key loses it.
- A monotone function of the key can keep keys local if it opts in through `ScalarUDFImpl::supports_range_key_locality_analysis`. That analysis supports single-key ranges only; compound keys are tracked upstream in #24644.

One catch for joins, at `enforce_distribution.rs:1658-1748`: a join never uses the subset rule, so a repartition is still added when an input has fewer partitions than `target_partitions`, unless `optimizer.preserve_file_partitions` is set and the partition count reaches it.

## What to find out

- On the latest release, with a custom scan that declares Range partitioning on both inputs of a join and equal split points: does the plan avoid a repartition? The reading says yes, subject to the catch above. Check by building the plan.
- Whether `EnsureRequirements` adapting one Range input to the other makes our alignment rule unnecessary. If it does, the rule comes off the list of things we decide ourselves.
- Whether a row key of `(locus, alleles)` hits the single-key limit.
- Which operators preserve Range partitioning and which drop it.
- Whether upstream has an issue or a plan for finishing Range support, and whether our alignment rule belongs upstream.

## If it does not hold

The fallback is local to `df_ext`: our own physical rule that recognises two aligned range-partitioned inputs and plans the join per partition.
Say on the physical-planning page that this is a decision DataFusion could not make for us, and list it with the other exceptions.

## Done when

- The physical-planning page states what was verified, on which release, and how.
- The decision block is marked decided: the alignment rule stays, with its reason, or comes off the list of exceptions.
