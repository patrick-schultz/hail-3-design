# Failures as columns

What DataFusion does with each way to store a failure, and what it costs to look for one.
The results and what they mean are on `docs/modules/expr.html#error-values`.

```sh
cargo build --release --example error_values
target/release/examples/error_values facts
target/release/examples/error_values bench
```

Each takes a second or two after the build.
Nothing else should be running on the machine for `bench`.

| Command | What it does |
| --- | --- |
| `facts` | Runs each operator on a value beside an error, on a struct of both, and on a union. Then a few divisions after a filter on the divisor, with their plans, and a filter that keeps what failed, over a Parquet file. |
| `bench` | Times loops and whole queries with and without checks, on one thread, for each of 24.6 million values. |

Writing a union to Parquet panics, which `facts` reports as `panics` and prints to standard error.
