# Add dense joins to the prototype

## The problem

The prototype runs no form that joins, and `lower` staying mechanical is a bet until it does (`docs/modules/lower.html#risks`).
Dense data tests this without sparse layouts in the way.

Three forms are missing: two relations in one statement, an aggregate with keys, and a large frame that is not a value.
Two everyday methods need them:

- `mt.annotate_rows(x = table[mt.key].x)`: a Lookup, then a read through its index field;
- `mt.group_rows_by(k).aggregate(...)`: a Group, then a reduce-by through its index field.

Both are built up to `restrict`, and `schedule` rejects them.
The generators have a second form with them, `joining_action` and `joining_pipeline`.
Use those in the suites of `schedule`, `lower` and `engine` as the steps below allow it, and then make them the only form.

## Steps

1. Look up in a small table, which is a search in a value and no join (`docs/modules/schedule.html#small-frames`).
   The scheduled Lookup adds its index field to the asking relation, so that reading that relation's own fields next to it is no join.
2. Look up in a large table that has the key of the rows: a join of two sorted inputs. Check that it adds no sort and no exchange when both sides are cut at the same keys.
3. Group the rows, with the aggregators as a DataFusion `GroupsAccumulator` (`docs/modules/df_ext.html`).
4. Allow the joins that are safe in a stage (`docs/modules/distributed.html#joins-as-tasks`), and add an exchange where a task writes a file for each partition that reads it (`docs/modules/distributed.html#what-can-be-a-task`).
5. Reach both methods from Python, with a way to write a table.

A table with a different key from the rows needs a large sort across tasks, which is an open decision (`docs/modules/distributed.html#sort-across-tasks`). Until it is made, that is an error that names the statement.

## Done when

- Both methods give what the model gives, on generated data, in one process and on workers.
- Every join in a plan can be pointed at in the scheduled frame, or the reason it cannot is on `docs/modules/lower.html`.
- The risks on `docs/modules/lower.html` and `docs/modules/distributed.html` say what was learned.
