# Dense calls against a hand-written sweep

The mean depth of each row over the dense calls of a generated VDS, by the plan that `lower` makes and by loops over the same Parquet files.
The results and what they mean are on `docs/topics/walkthroughs.html#dense-calls-against-a-sweep`.

```sh
benchmarks/dense_calls/run.sh
```

It takes about three minutes, half of it to build, and leaves about 130 MB in `target/dense-calls-benchmark`.
Nothing else should be running on the machine.
It installs a release build of the prototype in `python/.venv`; run `uv run maturin develop --uv` there for the usual one.

| File | What it is |
| --- | --- |
| `generate.py` | Writes a VDS: how many samples, how many strips of 4,096 rows, and how many rows a reference block covers. |
| `bench.py` | Times the plan. |
| `sweep.rs` | The loops. It is an example of `hail-exec`, so it reads with the same release of Parquet. |

A strip of `long.vds` has blocks that cover 50 rows, one of `short.vds` blocks that cover 5, and one of `wide.vds` 100,000 samples.
Both programs print the sum of the means, which has to be the same.
On macOS the allocator keeps large pieces of memory that were freed, so the peak is measured with `MallocLargeCache=0`.
That setting makes a run slower, so it is not used for the times.
