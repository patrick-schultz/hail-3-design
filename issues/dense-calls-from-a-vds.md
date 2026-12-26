# Make dense calls from a VDS in the prototype

## The problem

A VDS stores calls sparsely and reference data as runs along the genome (`docs/topics/continuous-dimensions.html#a-vds-as-fields`).
`hl.vds.to_dense_mt` combines the two, and is the smallest pipeline that needs both.
It is written out as frames and as a plan at `docs/topics/walkthroughs.html#canary-2-standardize`, by hand.

The Hail 2 layer writes `to_dense_mt` as a statement with two branches, and the model evaluates it; both agree with Hail 2 on a generated VDS.
The parts of its plan are built and tested alone: strips in `storage`, a tile of `first` in `aggregators`, and the ordered union in `df_ext`.
`schedule` does not make the plan yet: it rejects a statement with several branches.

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

1. **The pipeline.** Schedule and lower the statement as

   ```
   T  = S ⟕[st] γ[st; tile(first)(lo..hi, s, DP)](OrderedUnion[st](calls, runs))
   F0 = Unnest[v](T)
   ```

   where `st` is a strip, `lo..hi` are the rows that a run covers, and a call is a run of one row.
   `T` is written by hand in `crates/exec/src/tests/strips.rs`, on stored strips, and gives the dense calls with no sort and no exchange.

   - Decide first how a run finds its rows.
     Joined with the list of loci of its strip, as in the test, each run gets a copy of the list, and that is most of the time (`docs/topics/walkthroughs.html#copied-loci`).
     Three ways to avoid it: store the range of rows with each run, which ties the runs to the rows of one dataset;
     carry the list as an Arrow list view, which is copied by reference if DataFusion's joins keep it so;
     or send the loci of a strip to the aggregate once, before its calls and runs.
   - `exists` is a tile of Booleans, `tile(first)(lo..hi, s, true)`, with one byte and two bits for each cell.
     The cells of another tile that hold nothing yet say the same, if that proves too much.
   - Reach it from Python, which needs a way to write and open a VDS, and run `hl.agg.fraction(hl.is_defined(mt.LGT))` per row on the result, which needs `exists`.
2. **The measurement.** Compare it with a hand-written sweep, which is experiment 2 of `issues/run-the-first-experiments.md`, and measure the memory of the tiles.
   A strip of 4,096 rows and 100,000 samples takes 1.6 GB for each `int32` field, and twice that while the tile is turned.

The design has to change if the branches need a node of their own, or if the plan is much slower than the sweep.

## Done when

- `to_dense_mt` followed by a row aggregate gives what the model gives, on generated VDSs, in one process and on workers.
- The measurement and the placement are on the pages they concern.
- Forms that needed more than the tables on `docs/modules/lower.html` are recorded there.
