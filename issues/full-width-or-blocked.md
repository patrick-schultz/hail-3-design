# Compare boxes cut along the rows and along the columns

## The question

A task on dense entries can take some rows and every sample, or some blocks of 4,096 samples and many rows.
The prototype has only the first.
`docs/modules/schedule.html#why-cut-the-columns` says why the design has both, from sizes that were computed and not run.
We do not know where one shape becomes better than the other, or what storing entries in column blocks costs a plan that needs whole rows.

`docs/modules/schedule.html#order-measured` answers a smaller question: in a box that spans every column, the order of the loops matters little.
There a task kept 32 bytes for each sample and read no phenotypes.

The storage format waits for the answer, because it sets the size of the column blocks and how many of them share a file.

## Steps

Use generated data and hand-written plans, and measure time, the memory each task holds, and the bytes sent between tasks.

1. A statistic for each sample, at 100,000 and 1,000,000 samples, in tasks cut along the rows and in tasks cut along the columns.
2. A linear regression with 1, 10, 100 and 1,000 phenotypes, in the same two shapes.
   Its result is for each variant, so tasks cut along the columns have to merge.
3. Reading from files: whole rows, against column blocks with one and with several blocks in a file.
   Time a filter that keeps a few samples, and the entry steps of Canary 1, which need whole rows.
4. Run `benchmarks/loop_order` on a server (`issues/benchmarks-on-a-server.md`), whose cores have less cache.
   It decides whether a box that spans every column uses the blocked order, or the loop in tiles of `docs/topics/optimizations.html#opt-5`.
   For the loop in tiles, also measure what batches of 16 rows cost in memory.
5. Write the rule for the choice on `docs/modules/schedule.html#tasks-are-boxes`, with the sizes it rests on, and build it in `schedule` and `lower`.

## Done when

- The rule is on the page, with the measurements and the release.
- The prototype makes the choice.
- `docs/modules/storage.html#rows-and-entries-in-one-file` says what this means for column blocks.
