# Compare more of the prototype with Hail 2

## The problem

Three dense pipelines and two methods on a VDS were compared with Hail 2 (`docs/modules/engine.html#against-hail-2`).
The prototype runs more than that, and some of it was only compared with a loop, or not at all.

## Steps

Each comparison checks that both systems give the same result.

1. **The relatedness matrix.** Add Hail 2 to `benchmarks/matrix_product`.
   Say which BLAS library Hail 2 used, since most of the time is spent there.
2. **Dense calls from a VDS,** then the mean depth of each row. Add it to `benchmarks/vds_methods`, which has the same VDS for both systems.
3. **Groups of rows, and lookups** in a small and in a large table. Add them to `benchmarks/hail2`.
4. **More samples.** Run `sample_qc` and `interval_coverage` at three numbers of samples, such as 1,000, 4,000 and 16,000.
   The page expects the ratio to Hail 2 to grow with the number of samples, and this was not measured.
   Hail 2 took a minute for the coverage of 4,000 samples on one thread, so use several threads.

A group within a row is not built, and stays in `issues/run-the-first-experiments.md`.

## Done when

The results are on `docs/modules/engine.html`, also where Hail 2 is as fast or faster, and its risks no longer list what was measured.
