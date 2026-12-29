# Coverage by exon against a hand-written loop

What the reference blocks of a generated VDS add up to in each exon and sample, by the plan that `lower` makes and by loops over the same Parquet files.
The results and what they mean are on `docs/topics/walkthroughs.html#coverage-against-loops`.

```sh
benchmarks/coverage/run.sh
```

It uses the datasets of `benchmarks/dense_calls`, and writes them first if they are not there.
With those it takes about a minute.
Nothing else should be running on the machine.

`coverage.rs` is an example of `hail-exec`, and has both programs.
They print the sum of every result, which has to be the same.
With `metrics` in place of `plan` it prints the time of each operator.
