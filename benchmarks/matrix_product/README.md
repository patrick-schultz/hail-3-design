# A matrix product against a loop and Hail 2

The genetic relatedness matrix of generated calls, by the plan that `lower` makes, by a loop over the same Parquet files, and by Hail 2.
The plan and the loop multiply with the same function of `hail_core::tiles`, so the difference is all that is around it.
The results and what they mean are on `docs/topics/matrix-products.html#small-products-measured` and `docs/topics/matrix-products.html#measured`, and for Hail 2 on `docs/modules/engine.html#relatedness-against-hail-2`.

```sh
JAVA_HOME=<a JDK> benchmarks/matrix_product/run.sh
```

It takes about eight minutes, half of it Hail 2, and leaves about 80 MB in `target/matrix-product-benchmark`.
Nothing else should be running on the machine, and Hail 2 is given 16 GB of memory.
It installs a release build of the prototype in `python/.venv`; run `uv run maturin develop --uv` there for the usual one.

| File | What it is |
| --- | --- |
| `generate.py` | Writes a matrix table: how many samples, and how many files of 256 rows. |
| `bench.py` | Times the plan, or with `blocks` the plan of a matrix that is too large for a task. |
| `convert.py`, `hail2.py` | Write the same data for Hail 2, and time it. |
| `AccelerateBlas.java` | Lets Hail 2 multiply with Apple’s library. Without it, Hail 2 multiplies in Java on an ARM Mac, for which it has no BLAS. |
| `product.rs` | The loop. It is an example of `hail-exec`, so it reads with the same release of Parquet. |

They all print one cell of the matrix, which has to be the same.
