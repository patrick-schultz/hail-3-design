# Add dense joins to the prototype

## The problem

The prototype runs no form that joins, and `lower` staying mechanical is a bet until it does (`docs/modules/lower.html#risks`).
Dense data tests this without sparse layouts in the way.

Two everyday methods need them:

- `mt.annotate_rows(x = table[mt.key].x)`: a Lookup, then a read through its index field.
  It runs in one process: a small table is searched, and a large one that has the key of the rows is joined (`docs/modules/schedule.html#lookup-in-a-large-frame`).
- `mt.group_rows_by(k).aggregate(...)`: a Group, then a reduce-by through its index field.
  It needs an aggregate with keys, and is built up to `restrict`.

The generators have a second form with groups, `grouping_action` and `grouping_pipeline`.
Use those in the suites of `schedule`, `lower` and `engine` once groups run, and then make them the only form.

## Steps

1. Group the rows, with the aggregators as a DataFusion `GroupsAccumulator` (`docs/modules/df_ext.html`).
2. Allow the joins that are safe in a stage (`docs/modules/distributed.html#joins-as-tasks`), send `RangesExec` to them, and add an exchange where a task writes a file for each partition that reads it (`docs/modules/distributed.html#what-can-be-a-task`).
3. Reach both methods from Python, with a way to write a table.

A table with a different key from the rows needs a large sort across tasks, which is an open decision (`docs/modules/distributed.html#sort-across-tasks`). Until it is made, that is an error that names the statement.

## Done when

- Both methods give what the model gives, on generated data, in one process and on workers.
- Every join in a plan can be pointed at in the scheduled frame, or the reason it cannot is on `docs/modules/lower.html`.
- The risks on `docs/modules/lower.html` and `docs/modules/distributed.html` say what was learned.
