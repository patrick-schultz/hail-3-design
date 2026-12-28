# A matrix product against a loop

The genetic relatedness matrix of generated calls, by the plan that `lower` makes and by a loop over the same Parquet files.
Both multiply with the same function of `hail_core::tiles`, so the difference is all that is around it.
The results and what they mean are on `docs/topics/matrix-products.html#small-products-measured` and `docs/topics/matrix-products.html#measured`.

```sh
benchmarks/matrix_product/run.sh
```

It takes about four minutes, most of it to build, and leaves about 30 MB in `target/matrix-product-benchmark`.
Nothing else should be running on the machine, and it needs about 2 GB of memory.
It installs a release build of the prototype in `python/.venv`; run `uv run maturin develop --uv` there for the usual one.

| File | What it is |
| --- | --- |
| `generate.py` | Writes a matrix table: how many samples, and how many files of 256 rows. |
| `bench.py` | Times the plan, or with `blocks` the plan of a matrix that is too large for a task. |
| `product.rs` | The loop. It is an example of `hail-exec`, so it reads with the same release of Parquet. |

They all print one cell of the matrix, which has to be the same.
