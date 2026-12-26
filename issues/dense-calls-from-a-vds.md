# Make dense calls from a VDS in the prototype

## The problem

A VDS stores calls sparsely and reference data as runs along the genome (`docs/topics/continuous-dimensions.html#a-vds-as-fields`).
`hl.vds.to_dense_mt` combines the two, and is the smallest pipeline that needs both.
It is written out as frames and as a plan at `docs/topics/walkthroughs.html#canary-2-standardize`, by hand; nothing of it is built.

The Hail 2 layer writes `to_dense_mt` as a statement with two branches, and the model evaluates it; both agree with Hail 2 on a generated VDS.
There is no plan for it yet: `schedule` rejects a statement with several branches.

## The slice

- A locus is an `int32` position, and the genome is the positions of one contig.
- A strip is three files over the same stretch of the genome: rows, calls and runs.
  The writer cuts runs at the edges of strips, and a task reads whole strips, so nothing is exchanged before the aggregate.
- A stored call names its row by number, not by locus.
- There are no column blocks: a strip holds every sample.
- A call is one row of a plan, and so is a run. `covered` means that a run is stored.
  Both are open decisions (`docs/modules/layout.html#vds-placement`, `docs/topics/continuous-dimensions.html#what-covered-stores`), and this does not close them.
- `restrict` removes unused fields through the branches. A filter after `to_dense_mt` stays after it.

## Steps

1. **The parts.** Each is tested through its module's suite:
   the two sparse layouts and missing rows in `layout`; a writer and a reader for small VDSs in `storage`; `first` with a tile as its state in `aggregators`; the ordered union in `df_ext`.
2. **The pipeline.** Schedule and lower the statement as

   ```
   T  = S ⟕[st] γ[st; each(each(first))(lo..hi, s, DP)](OrderedUnion[st, branch](calls, runs))
   F0 = Unnest[v](T)
   ```

   where `st` is a strip, `lo..hi` are the rows that a run covers, and a call is a run of one row.
   Reach it from Python, and run `hl.agg.fraction(hl.is_defined(mt.LGT))` per row on the result, which needs `exists`.
   Find out how `exists` is best computed: as a tile of Booleans, or from the cells of `first` that hold nothing yet.
3. **The measurement.** Compare it with a hand-written sweep, which is experiment 2 of `issues/run-the-first-experiments.md`, and measure the memory of the tiles.
   A strip of 4,096 rows and 100,000 samples takes 1.6 GB for each `int32` field.

The design has to change if the branches need a node of their own, or if the plan is much slower than the sweep.

## Done when

- `to_dense_mt` followed by a row aggregate gives what the model gives, on generated VDSs, in one process and on workers.
- The measurement and the placement are on the pages they concern.
- Forms that needed more than the tables on `docs/modules/lower.html` are recorded there.
