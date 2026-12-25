# Make dense calls from a VDS in the prototype

Blocked by: `issues/dense-joins-in-the-prototype.md`

## The problem

A VDS stores calls sparsely and reference data as runs along the genome (`docs/topics/continuous-dimensions.html#a-vds-as-fields`).
`hl.vds.to_dense_mt` combines the two, and is the smallest pipeline that needs both.
It is written out as frames and as a plan at `docs/topics/walkthroughs.html#canary-2-standardize`, by hand; nothing of it is built.

New here are locus keys, a continuous dimension, two sparse layouts, strips and column blocks as coordinates, statements with several branches, missing rows, and the ordered union.

## Steps

1. Propose the smallest slice: `to_dense_mt` for one field, on one contig, with no interval filter.
2. Settle what the reader presents, as far as the slice needs it: `docs/modules/layout.html#vds-placement`, which experiment 5 of `issues/run-the-first-experiments.md` decides, and `docs/topics/continuous-dimensions.html#what-covered-stores`.
3. Generate small VDSs, and give the model the meaning of a continuous dimension and of branches (`docs/modules/frames.html#branches`).
4. Add the layouts, the kernels and the plan, and test each through its module's suite.
5. Reach it from Python, and run a call rate per row on the result.
6. Measure it against a hand-written sweep, which is experiment 2 of `issues/run-the-first-experiments.md`.

## Done when

- `to_dense_mt` followed by a row aggregate gives what the model gives, on generated VDSs, in one process and on workers.
- The measurement and the placement are on the pages they concern.
- Forms that needed more than the tables on `docs/modules/lower.html` are recorded there.
