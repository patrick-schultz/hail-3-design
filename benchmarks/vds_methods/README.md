# Two methods on a VDS, and dense calls, against Hail 2

`hl.vds.sample_qc`, `hl.vds.interval_coverage`, and the mean depth of each row of `hl.vds.to_dense_mt`, on the same generated VDS of 1,000, 4,000 and 16,000 samples, by the plan that `lower` makes and by Hail 2.
`sample_qc` is also run by a hand-written loop over the prototype's Parquet files.
The results and what they mean are on `docs/modules/engine.html#sparse-against-hail-2`.

```sh
JAVA_HOME=<a JDK> benchmarks/vds_methods/run.sh
```

It takes about 25 minutes, nearly all of it Hail 2, and leaves about 2 GB in `target/vds-methods-benchmark`.
A later run uses the data again; delete that directory to start over.
Nothing else should be running on the machine.
It installs a release build of the prototype in `python/.venv`; run `uv run maturin develop --uv` there for the usual one.

`run.sh` also spreads the calls and blocks of 1,000 samples over 4,000 and 16,000, which shows the work that is done for samples without any.

| File | What it is |
| --- | --- |
| `generate.py`, `convert.py` | Write the data with the prototype, then the same data as a VDS of Hail 2. |
| `vds_methods.rs` | Times the plan and the loop. It is an example of `hail-exec`. With `metrics` in place of `plan` it prints the time of each operator. |
| `hail2.py` | Times Hail 2. It computes the results and does not return them. |
| `../dense_calls/bench.py` | Times the prototype on dense calls. |
| `compare.py` | Fails if the results differ. |

The programs are in `crates/core/src/testing/sparse.rs`.
They have every output of the methods but the four ratios of `sample_qc`, which are missing where they would divide by 0: that needs a conditional, which the prototype does not have.
