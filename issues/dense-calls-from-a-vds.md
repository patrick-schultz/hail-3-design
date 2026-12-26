# Make dense calls from a VDS in the prototype

## The problem

A VDS stores calls sparsely and reference data as runs along the genome (`docs/topics/continuous-dimensions.html#a-vds-as-fields`).
`hl.vds.to_dense_mt` combines the two, and is the smallest pipeline that needs both.
It is written out as frames and as a plan at `docs/topics/walkthroughs.html#canary-2-standardize`.

The prototype runs `to_dense_mt`, with row and column annotations and filters after it, on a VDS stored in strips, in one process.
It needed no node of its own. Nothing of it can be reached from Python yet, and it has not run on workers.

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

1. **From Python, and on workers.**
   - Write and open a VDS from Python.
   - Run `hl.agg.fraction(hl.is_defined(mt.LGT))` per row on the result. It needs `exists`, which is a tile of Booleans.
   - Run the same pipelines on workers, where a task has whole strips.
2. **The measurement.** Compare it with a hand-written sweep, which is experiment 2 of `issues/run-the-first-experiments.md`, and measure the memory of the tiles.
   A strip of 4,096 rows and 100,000 samples takes 1.6 GB for each `int32` field, and twice that while the tile is turned.

The design has to change if the plan is much slower than the sweep.

## Done when

- `to_dense_mt` followed by a row aggregate gives what the model gives, on generated VDSs, in one process and on workers.
- The measurement and the placement are on the pages they concern.
- Forms that needed more than the tables on `docs/modules/lower.html` are recorded there.
