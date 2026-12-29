# Run pipelines on entries that stay sparse

Decides: `docs/modules/primitives.html#ten-primitives`

## The problem

The prototype runs programs over the calls of a VDS that stay sparse (`docs/modules/lower.html#sparse-lists`).
Over the reference data it only makes dense calls, and any other statement is an error.
So these parts of the design have not run (`docs/modules/lower.html#risks`):

- a weight that is the length of a run, together with a condition;
- an index field from the loci of a run into intervals, and what is reduced through it;
- lists on the side of a join that may be missing (`docs/modules/lower.html#missing-rows`).

Nor has anything over sparse calls been timed or compared with Hail 2 as a whole.

## The pipelines

Two methods of Hail 2, so that the results can be compared directly.
One output of each kind is shown; the others have the same form.

**`hl.vds.sample_qc`:**

```
C [sample] = read vds.C {s}
R [variant] = read vds.R {alleles}
V [variant, sample] = read vds.V {LGT, LA, GQ}
Ref [genome, sample] = read vds.Ref {GQ}

K [variant] = { kinds[v] = allele_kinds(R.alleles[v]) }
E [variant, sample] = { GT[v, s] = lgt_to_gt(V.LGT[v, s], V.LA[v, s]) }
F [variant] = { ac[v] <- allele_counts(E.GT[v, s]) }

F1 [sample] = {
  gq_20[s] <- count()  where V.GQ[v, s] >= 20
  n_het[s] <- count()  where is_het(E.GT[v, s])
  n_singleton[s] <- sum(n_singletons(E.GT[v, s], F.ac[v]))
  n_transition[s] <- sum(n_of_kind(E.GT[v, s], K.kinds[v], 'ti'))
}
F2 [sample] = { gq_20[s] <- count()  where Ref.GQ[p, s] >= 20  weight bp(p) }
F3 = C + { gq_20[s] = F1.gq_20[s] + F2.gq_20[s], n_het[s] = F1.n_het[s] }
```

Scheduled, with `variant = (strip, v)` and `genome = (strip, p)`:

```
R [strip, v : variant] {+ at = coord} = read vds.R {alleles}
S [strip][v] = R.{at}[strip, v] + { kinds[strip][v] = allele_kinds(R.alleles[strip, v]) }
V [strip, sample] = read vds.V {LGT[sparse v : variant] fill NA, LA[…] fill NA, GQ[…] fill NA}
@recompute
V1 = V + { GT[strip, s][sparse v : variant] = lgt_to_gt(V.LGT[strip, s][v], V.LA[strip, s][v])  fill NA }
F = S + { ac[strip][v] <- allele_counts(V1.GT[strip, s][S.at[strip][v]]) }
F1 [sample] = {
  gq_20[s] <- count()  where V1.GQ[strip, s][F.at[strip][v]] >= 20  fill 0i64
  n_singleton[s] <- sum(n_singletons(V1.GT[strip, s][F.at[strip][v]], F.ac[strip][v]))  fill 0i64
}
Ref [strip, sample] = read vds.Ref {GQ[sparse p : run] fill NA}
F2 [sample] = { gq_20[s] <- count()  where Ref.GQ[strip, s][p] >= 20  weight bp(p)  fill 0i64 }
F3 = C + { gq_20[s] = (F1.gq_20[s] else 0i64) + (F2.gq_20[s] else 0i64) }
```

```
F   = γ[strip; first(at), first(kinds), scatter(allele_counts)(place, count, GT)](OrderedUnion[strip](S, V1 ⋈[strip] S))
F1  = γ[s; over(count), over(sum), …](V1 ⋈[strip] F)
F2  = γ[s; over(count) weighted by hi − lo](Ref)
F3  = C ⟕[s] F1 ⟕[s] F2
```

`F` reduces over the samples and `F1` over the variants, while the calls are sorted by sample.
So this also shows what a second order inside a strip costs.
`S` is an input of the union, so every variant has a count, also one that nobody has a call at.
`LA` holds places in `alleles`, as in Hail 2, until `issues/alleles-as-a-dimension.md`.

**`hl.vds.interval_coverage`,** which is Canary 2 (a) (`docs/topics/walkthroughs.html#canary-2-coverage`):

```
G [genome] {+ x_of: ->? exon (ord)} = lookup(Genome.{locus} in X, contains)
F [exon, sample] = { sum_dp[G.x_of[p], s] <- sum(Ref.DP[p, s])  weight bp(p) }
F1 [exon, sample] = { mean_dp[x, s] = F.sum_dp[x, s] / X.size[x] }
```

```
@materialize
G [] = { x_of[][sparse p : run]: ->? exon (ord) = lookup(Genome.locus[p] in X.interval, contains)  fill NA }
Ref [strip, sample] = read vds.Ref {DP[sparse p : run] fill NA}
F [strip, exon] = {
  sum_dp[strip, G.x_of[][(strip, p)]][s] <- sum(Ref.DP[strip, s][p])  weight bp(p)  fill 0i64
}
F1 [exon] = { sum_dp[x][s] <- sum(F.sum_dp[strip, x][s])  fill 0i64 }
F2 = X + { mean_dp[x][s] = (F1.sum_dp[x][s] else 0i64) / X.size[x] }
```

```
F   = γ[strip, x; each(sum)(s, DP, bp)](Unnest(intersect(Ref, G)))    -- a row for each block and exon that meet
F1  = γ[x; each(sum)](F)
F2  = X ⟕[x] F1
```

Its result has a row for each interval, also for one that no reference block reaches.
It aligns two lists of runs, those of a sample and the exons.
A tile of exons by samples, as for dense calls, would need no row for each overlap, but an aggregator of its own.

`C` and `X` have every row, so neither pipeline needs `for every`, which stays untested.

A list has the calls or the blocks of a sample in a strip (`docs/modules/layout.html#vds-placement`).
`benchmarks/placement` has hand-written plans for the counts of `sample_qc`.
Two things in them are worth keeping: the allele counts of a strip are one list, which calls are added to and read from by their place, so nothing is sorted by variant; and where no variant was filtered, the place is a subtraction and not a search.

## Steps

1. Add the reference data to `sample_qc`, whose calls are built, then build `interval_coverage`.
   Record each place where the plan did not follow from the printed statement.
2. Compare the results with Hail 2's, and the time with Hail 2 and with a plain loop.
   Watch `take_places` on lists of lists, such as `F.ac`: it copies the inner list for every call.
3. Bring the pages below up to date.
4. Say whether the plans went through the ten primitives, or `lower` chose them from the brackets.

## Pages that still have a row for each call and block

- `docs/topics/walkthroughs.html#canary-2-coverage` and `docs/topics/walkthroughs.html#canary-2-standardize`: the reads of `vds.V` and `vds.Ref`, what follows from them, and the plans.
- `docs/modules/aggregators.html#entry-aggregates-on-any-layout`: the columns for `V` and `Ref`.
- `docs/modules/primitives.html#the-layout-interface-ten-primitives`: a column for nested runs, and which columns are still in use.
- `docs/topics/optimizations.html#opt-8`: the row count as an estimate of sparsity, which now has to come from the statistics of the files.

## Done when

- Both methods give what the model and Hail 2 give, in one process and on workers.
- The open decision is closed, and the pages above are up to date.
- `docs/modules/lower.html#risks` says which sparse forms hold.
