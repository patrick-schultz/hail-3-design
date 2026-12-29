# Calls and reference blocks as rows or as lists

The same generated calls and reference blocks, stored in two ways: a row for each one, or a row for each sample in a strip, with lists.
Hand-written plans do the same work on both, next to loops over the files that have rows.
The results and what they mean are on `docs/modules/storage.html#rows-as-lists`.

```sh
benchmarks/placement/run.sh
```

It takes about two minutes, half of it to build, and leaves about 340 MB in `target/placement-benchmark`.
Nothing else should be running on the machine.

| Work | What it is |
| --- | --- |
| `read` | Only the scan, of the columns that `calls` or `blocks` reads. |
| `calls` | The counts of `hl.vds.sample_qc` on the calls: the alleles of each row, read again at each call to find singletons, and three thresholds of `GQ`, for each sample. |
| `blocks` | Its counts on the reference data: the bases over each threshold, for each sample. |
| `dense` | The mean depth of each row over dense calls, as in `benchmarks/dense_calls`, whose loop is used here too. |

| Way | What it is |
| --- | --- |
| `rows` | Stored and read as rows. |
| `lists` | Stored and read as lists. |
| `rows as lists` | Stored as rows. The scan finds where the sample changes, and gives lists that share the memory of the rows. |
| `array_agg` | Stored as rows, which DataFusion's `array_agg` makes into lists. |

A list of `long` has about 80 calls and 75 blocks, one of `short` 80 calls and 740 blocks, and one of `thin` 20 of each.
Every way of doing some work prints the same `check`.
`EXPLAIN=1 target/release/examples/placement bench DIR 1` prints the plans.

What is simpler than in Hail 2: every row has two alleles, so there is no `LA`, and the allele counts are found by the place in the strip.

| File | What it is |
| --- | --- |
| `placement.rs` | Writes the data, and times. It is an example of `hail-exec`. |
| `plans.rs`, `loops.rs` | The plans and the loops. |
| `kernels.rs`, `pack.rs` | The functions and the operator that the plans need and the prototype does not have. |
