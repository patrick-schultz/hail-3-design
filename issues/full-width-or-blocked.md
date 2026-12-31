# Choose between boxes cut along the rows and along the columns

## The question

A task on dense entries can take some rows and every sample, or some blocks of 4,096 samples and many rows.
The prototype has only the first.
In hand-written plans the second was better for a result per sample, and the first for a result per variant (`docs/modules/schedule.html#why-cut-the-columns`).
Those plans had their entries in memory.
Reading every column block took no longer than reading whole rows (`docs/modules/storage.html#vortex`).
We do not know what putting the blocks together costs a plan that needs whole rows.

The storage format waits for the answer, because it sets the size of the column blocks and how many of them share a file.

## Steps

Use generated data.

1. Run the entry steps of Canary 1, which need whole rows, on files of whole rows and on files of column blocks.
   Try one and several blocks in a file.
2. Run `benchmarks/loop_order` and `benchmarks/task_shape` on a server (`issues/benchmarks-on-a-server.md`), whose cores have less cache.
   The first decides whether a box that spans every column uses the blocked order, or the loop in tiles of `docs/topics/optimizations.html#opt-5`.
   For the loop in tiles, also measure what batches of 16 rows cost in memory.
3. Build boxes of one column block in `schedule` and `lower`, chosen by the rule on `docs/modules/schedule.html#tasks-are-boxes`.
4. Decide what the rule cuts when the fields of the samples do not fit in memory.
   Time a regression that cuts the phenotypes, and reads the entries once for each part.

## Done when

- The prototype makes the choice, by a rule that is on the page.
- `docs/modules/storage.html#rows-and-entries-in-one-file` says what this means for column blocks.
