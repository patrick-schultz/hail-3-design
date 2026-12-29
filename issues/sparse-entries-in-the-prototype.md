# Run pipelines on entries that stay sparse

Decides: `docs/modules/layout.html#vds-placement`, `docs/modules/primitives.html#ten-primitives`

## The problem

The prototype reads a VDS only to make dense calls from it, strip by strip.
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

Neither aligns two sparse lists, and we know of no operation that does (`docs/modules/fibers.html#risks`).

## Steps

1. **Choose the placement.**
   Store the same generated calls and reference blocks as one row for each, and as one row per sample and strip with lists.
   With hand-written plans, time both on the counts above and on making dense calls, next to the loop in `benchmarks/dense_calls`, with short and with long runs.
   This comes first because it decides which plans the rest builds.
2. Write both pipelines as unscheduled and as scheduled frames.
3. Build `sample_qc` on the calls alone, then add the reference data, then build `interval_coverage`.
   Build what they need of `combine`, with its suite against the model.
   Record each place where the plan did not follow from the printed statement.
4. Compare the results with Hail 2's, and the time with Hail 2 and with a plain loop.
5. Say whether the plans went through the ten primitives, or `lower` chose them from the brackets.

## Done when

- Both methods give what the model and Hail 2 give, in one process and on workers.
- The two open decisions are closed, with the measurements behind the first.
- `docs/modules/lower.html#risks` says which sparse forms hold.
