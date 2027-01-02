# Choose the size of a column block, and which way a task is cut

## The question

Stored entries are cut into column blocks (`docs/topics/why-layouts.html#column-blocks`).
Two things about them are open: how large a block is by default, with how many of them in a file, and which shape of task reads them.

A task on dense entries can take some rows and every sample, or some blocks of 4,096 samples and many rows.
The prototype has only the first.
In hand-written plans the second was better for a result per sample, and the first for a result per variant (`docs/modules/schedule.html#why-cut-the-columns`).
Those plans had their entries in memory.
Reading every column block took as long as reading whole rows from Vortex, and 8% longer from Parquet (`docs/modules/storage.html#vortex`).
We do not know what putting the blocks together costs a plan that needs whole rows.

The storage format waits for the answer, because it has to set the two defaults.

## Steps

Use generated data.

1. Run the entry steps of Canary 1, which need whole rows, on files of whole rows and on files of column blocks.
   Try blocks of several sizes, and one and several blocks in a file.
2. Run `benchmarks/loop_order` and `benchmarks/task_shape` on a server (`issues/benchmarks-on-a-server.md`), whose cores have less cache.
   The first decides whether a box that spans every column uses the blocked order, or the loop in tiles of `docs/topics/optimizations.html#opt-5`.
   For the loop in tiles, also measure what batches of 16 rows cost in memory.
3. Build boxes of one column block in `schedule` and `lower`, chosen by the rule on `docs/modules/schedule.html#tasks-are-boxes`.
4. Decide what the rule cuts when the fields of the samples do not fit in memory.
   Time a regression that cuts the phenotypes, and reads the entries once for each part.

## Done when

- The prototype makes the choice, by a rule that is on the page.
- The default size of a column block, and how many share a file, are chosen from these times.
- `docs/modules/storage.html#rows-and-entries-in-one-file` says what this means for column blocks.
