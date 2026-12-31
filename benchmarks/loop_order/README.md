# Whole rows against blocks of samples

The same dense entries as one row for each variant, or as one row for each variant and block of 4,096 samples.
The results and what they mean are on `docs/modules/schedule.html#order-measured`.

```sh
benchmarks/loop_order/run.sh
```

It takes about three minutes and up to 5 GB of memory, and leaves no data.
Nothing else should be running on the machine.

| Work | What it is |
| --- | --- |
| `columns` | The mean of `DP` and of its square, for each sample, over the entries with `DP >= 10`. |
| `canary` | The same, after a filter on what is counted in each row. It has the entry steps of Canary 1, without groups of samples. |

| Way | What it is |
| --- | --- |
| `loop, full` | A loop over whole rows. |
| `loop, full in tiles` | The same, but it takes 16 rows at once and goes through their samples 4,096 at a time. |
| `loop, blocked` | A loop over blocks, and the rows in each. For `canary` it goes through the entries twice. |
| `plan, …` | The same as DataFusion plans, with the prototype's functions. |

The entries are in memory, because reading them takes longer than the work and would hide the differences; `decode` times that by itself.
Each thread is a task with the same 200 million entries, so with more threads there is more work and not less time.
`boxes` cuts the rows of one task into parts and merges their results.
Every way of doing some work prints the same `check`.
`EXPLAIN=1` prints plans.
