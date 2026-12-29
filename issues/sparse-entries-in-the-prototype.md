# Run pipelines on entries that stay sparse

Decides: `docs/modules/primitives.html#ten-primitives`

## The problem

The prototype reads the calls and the reference data of a VDS as lists, but only to make dense calls from them, strip by strip.
Any other statement over them is an error.
So these parts of the design have not run (`docs/modules/lower.html#risks`):

- a reduction of stored calls that keeps some top-level variables;
- the result of such a reduction, read again at the calls;
- `for every`, with the missing rows it brings back (`docs/modules/lower.html#missing-rows`);
- which inputs may be missing, and what a missing row reads as (`docs/modules/combine.html#fills-and-the-one-rule-for-combining`).

## The pipelines

Two methods of Hail 2, so that the results can be compared directly.

**`hl.vds.sample_qc`.**
It counts the alleles of each variant, reads the counts again at each call to find singletons, and adds bases from the reference data, weighted by length:

```
F [variant] = { ac[v] <- allele_counts(gt(V.LGT[v, s], V.LA[v, s])) }        # from the stored calls only
F1 [sample] = {
  n_singleton[s] <- sum(singletons(gt(V.LGT[v, s], V.LA[v, s]), F.ac[v]))
  over_gq[s] <- count()  where V.GQ[v, s] >= 20                              # and the other thresholds
}
F2 [sample] = { over_gq[s] <- count()  where Ref.GQ[p, s] >= 20  weight bp(p) }
F3 [sample] = {
  n_singleton[s] = F1.n_singleton[s]
  over_gq[s] = F1.over_gq[s] + F2.over_gq[s]
}
```

`F` reduces over the samples and `F1` over the variants, while the calls are sorted by sample.
So this also shows what a second order inside a strip costs.

**`hl.vds.interval_coverage`,** which is Canary 2 (a) (`docs/topics/walkthroughs.html#canary-2-coverage`).
Its result has a row for each interval, also for one that no reference block reaches.
That is the left join after an aggregate, with lists on the side that may be missing.

A list has the calls or the blocks of a sample in a strip (`docs/modules/layout.html#vds-placement`).
`benchmarks/placement` has hand-written plans for the counts of `sample_qc`, with one trick worth keeping: the allele counts of a strip are one list, which calls are added to and read from by their place, so nothing is sorted by variant.

Neither aligns two sparse lists, and we know of no operation that does (`docs/modules/fibers.html#risks`).

## Steps

1. Write both pipelines as unscheduled and as scheduled frames.
2. Build `sample_qc` on the calls alone, then add the reference data, then build `interval_coverage`.
   Build what they need of `combine`, with its suite against the model.
   Record each place where the plan did not follow from the printed statement.
3. Compare the results with Hail 2's, and the time with Hail 2 and with a plain loop.
4. Bring the pages below up to date.
5. Say whether the plans went through the ten primitives, or `lower` chose them from the brackets.

## Pages that still have a row for each call and block

- `docs/topics/walkthroughs.html#canary-2-coverage` and `docs/topics/walkthroughs.html#canary-2-standardize`: the reads of `vds.V` and `vds.Ref`, what follows from them, and the plans.
- `docs/modules/aggregators.html#entry-aggregates-on-any-layout`: the columns for `V` and `Ref`.
- `docs/modules/primitives.html#the-layout-interface-ten-primitives`: a column for nested runs, and which columns are still in use.
- `docs/topics/optimizations.html#opt-8`: the row count as an estimate of sparsity, which now has to come from the statistics of the files.

## Done when

- Both methods give what the model and Hail 2 give, in one process and on workers.
- The open decision is closed, and the pages above are up to date.
- `docs/modules/lower.html#risks` says which sparse forms hold.
