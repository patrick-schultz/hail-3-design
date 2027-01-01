# Tasks cut by rows against tasks cut by samples

The same work on dense entries as tasks that take some rows and every sample, or a block of 4,096 samples and many rows.
The results and what they mean are on `docs/modules/schedule.html#why-cut-the-columns`.

```sh
benchmarks/task_shape/run.sh
```

It takes about six minutes and up to 8 GB of memory.
Up to 8 GB of files that tasks exchange are on the disk at a time, in the system's directory for temporary files, and each run deletes its own.
Nothing else should be running on the machine.

| Work | What it is |
| --- | --- |
| `statistics` | The mean of `DP` and of its square, for each sample, over the entries with `DP >= 10`. |
| `filtered` | The mean of `DP` for each sample, over the variants whose call rate is above 0.95. Tasks cut by samples need two plans for it, and the time is that of both. Then the same mean over every variant. |
| `regression` | For each variant and phenotype, the sum of the phenotype times the alternate alleles, and its sum where the call is missing. |

The tasks run on the prototype's `distributed` module, with threads of one process as the workers.
The entries are in memory, and a plan goes through the same ones many times, so no time includes reading them.
The memory that is printed leaves out the entries, and the phenotypes, which are printed by themselves as what a worker would hold.

For each stage it prints the tasks, their time, the bytes they wrote, and the most memory allocated until then.
What the last stage writes is the result, unless the driver still merges it.
Every way of doing some work prints the same `check`, and `EXPLAIN=1` prints the plans.
