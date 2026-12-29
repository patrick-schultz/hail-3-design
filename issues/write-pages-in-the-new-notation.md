# Write the pages in the new notation

## The problem

`docs/topics/notation.html` holds the notation for frames, which the prototype prints and parses.
`docs/modules/frames.html`, `docs/modules/schedule.html` and `docs/modules/layout.html` use it.
The examples on other pages are in an older notation, which hides details that change a plan:

- facts of index fields, sharing marks, cuts and the loop order are in comments or banners (`# with up_c`, `# materialize`, `# cut into 3 by rid`, `loops:`);
- two dimensions with one label look the same;
- a reduction is `x[r] = agg over c of …` in one form and `x[r] += agg(…)` in the other;
- `else` is also what a missing row reads as, which is now `fill`;
- `{…}` is also a subscript, `x[r]{k}`, which is now `x[r][map k]`, or `x[r][sparse c]` for a list with only some places.

## Steps

1. Write the examples of `docs/topics/walkthroughs.html` in it.
   Canary 1 is below.
2. Write the examples on the other pages in it.
   These have some of the old notation: `docs/index.html`, `docs/modules/aggregators.html`, `docs/modules/combine.html`, `docs/modules/hail2.html`, `docs/modules/hail-python.html`, `docs/modules/lower.html`, `docs/modules/restrict.html`, `docs/modules/tiles.html`, `docs/topics/algebra.html`, `docs/topics/combiner.html`, `docs/topics/continuous-dimensions.html`, `docs/topics/matrix-products.html`, `docs/topics/nested-aggregator-fast-paths.html`, `docs/topics/optimizations.html`, `docs/topics/prior-art.html`, `docs/topics/reordering.html`, `docs/modules/distributed.html`, `docs/topics/run-groups.html` and `docs/topics/statistical-methods.html`.

An example that the prototype can parse gets the class `unscheduled` or `scheduled`, so that a test reads it.

## Canary 1, scheduled

```
dims:
  row : key(locus, alleles)
  col : unkeyed
grids:
  row = (st, r) by data.strips
  col = (cb, c) by data.col_blocks

C  [col]                          = read data.C {s, pop, cohort, mean_dp}
C1 [col1 : kept] {+ up_c = coord} = filter(C, pop == 'EUR')
G  [grp : key(cohort)] {cohort}   = group(C1, cohort)

@materialize
Q  [][grp]                        = G.{cohort}[g]

C2 = C1 + { to_g[c1]: -> grp (onto) = lookup(C1.cohort[c1] in Q.cohort) }

@materialize
K  [][col1]                       = C2.{up_c, s, pop, cohort, mean_dp, to_g}[c1]

F0 [row] = read data.R {AF, alleles}[row],
                data.E {GT, DP}[row][K.up_c[][col1]]
           boxes (st: 8)

F1 [row1 : kept] {+ up_r = coord} = filter(F0, AF > 0.01)

F2 = F1 + {
  exists[r1][c1]        = coalesce(F1.DP[r1][c1] >= 10, False)
  ac[r1][K.to_g[][c1]] <- allele_counts(F1.GT[r1][c1])             where exists[r1][c1]
  seen[r1][K.to_g[][c1]] <- count()                                where exists[r1][c1]
  cs[r1][g]             = call_stats(ac[r1][g], len(F1.alleles[r1]))
  qc[r1]               <- dict(Q.cohort[][g], cs[r1][g])           where seen[r1][g] > 0
}

F3 [row2 : kept] {+ up_r1 = coord} = filter(F2, qc['A'].AN > 100)

S [] = {
  sqc[][c1] <- stats(F3.DP[r2][c1])                                where F3.exists[r2][c1]
}

Out [col1] = K.{s, pop, cohort, mean_dp}[][c1] + {
  sqc[c1] = S.sqc[][c1]
}
Out2 [col2 : key*(s)] {+ up_s: -> col1 (1:1, onto)} = sort(Out, s)
write Out2 to path
```

## Done when

- The pages in `docs/` use the new notation, and the checks pass.
- No example that the prototype could parse is left without a class.
