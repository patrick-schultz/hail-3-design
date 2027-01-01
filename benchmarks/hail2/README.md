# Against Hail 2 and a plain loop

The same pipelines on the same generated data, run by the prototype on Parquet and on Vortex files, by Hail 2, and by a hand-written Rust loop over the Parquet files.
The results and what they mean are on `docs/modules/engine.html#against-hail-2`.

```sh
JAVA_HOME=<a JDK> benchmarks/hail2/run.sh
```

It takes about nine minutes, half of it Hail 2 on one thread, and leaves about 1.7 GB in `target/hail2-benchmark`.
A later run uses the data again; delete that directory to start over.
Nothing else should be running on the machine.

| File | What it is |
| --- | --- |
| `pipelines.py` | The pipelines, the same text for both versions of Hail. Three read the genotypes alone, and the others also have a group of rows, or a lookup in a small or a large table. |
| `generate.py`, `convert.py` | Write the data with the prototype in both formats, then the same data as a Hail 2 matrix table. |
| `bench.py` | Times one system with a number of threads, and saves what each pipeline gave. |
| `compare.py` | Fails if the systems, or the two formats, gave different results. |
| `plain_loop.rs` | The loop. It is an example of `hail-exec`, so it reads with the same release of Parquet. |
| `NoForkLocal.java` | Without it Hadoop starts a `chmod` process for each file that Hail 2 writes on macOS. |

The loop has only the first three pipelines.
To add a pipeline, add it to `pipelines.py`.
