# The prototype's data in Vortex

The same generated data as Parquet, written the way the prototype writes it, and as Vortex files, read by the same plans.
The results and what they mean are on `docs/modules/storage.html#vortex`.

```sh
benchmarks/vortex/run.sh
```

It takes about ten minutes the first time, more than half of it to build and to write the data, and leaves about 4 GB in `target/vortex-benchmark`.
Nothing else should be running on the machine.
This is a package of its own, with its own lock file, so that nobody who builds the prototype has to build Vortex.

| Command | What it does |
| --- | --- |
| `dense DIR SAMPLES FILES` | Writes `GT`, `DP` and `GQ` as whole rows, and as a row for each block of 500 samples. Writes tiles of 512 by 512 doubles too. |
| `convert DIR` | Writes what `benchmarks/placement` generated again, as Vortex files. |
| `scan DIR THREADS [ONLY]` | Times scans of the first, and measures their memory. A last run counts the bytes and requests. |
| `sparse DIR THREADS` | Times the plans of `benchmarks/placement` on the second. |
| `order DIR` | Fails if rows come out of order from a scan that declares one. |
| `send DIR` | Runs a filter and a grouping as tasks, whose plans are written to bytes and read again. |

| Form | What it is |
| --- | --- |
| `parquet` | As the prototype writes it, with Zstd. |
| `parquet-raw` | The same without Zstd. |
| `vortex` | What Vortex writes unless told otherwise, but with fewer rows in a piece, because a row has thousands of entries. |
| `vortex-lists` | With `vortex.list`, a layout that Vortex calls experimental, which keeps offsets apart from elements. |
| `vortex-compact` | With Pco and Zstd. |

Every form of the same data has to give the same `check`.
`AHEAD=1` makes a scan read one piece ahead on each thread.
`EXPLAIN=1` prints plans.

On a local disk Vortex asks the store for a file once, and then reads it without the store.
So bytes and requests are counted on a store that never gives out an open file, and nothing is timed on it.

| File | What it is |
| --- | --- |
| `codec.rs` | Sends a scan of Vortex files to a worker. |
| `store.rs` | The store that counts. |
| `files.rs`, `dense.rs` | Write the files. |
| `scans.rs`, `sparse.rs` | What is timed. |
