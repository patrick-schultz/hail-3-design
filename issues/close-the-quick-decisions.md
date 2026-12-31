# Close the decisions that need no more work

## The problem

Ten open decisions have a lean, or a form that nothing needs yet.
They stay open because nobody has sat down to close them, and they hide the ones that need work.

## Steps

Go through them in one sitting.
The proposals are starting points, not agreed.

| Decision | Proposal |
| --- | --- |
| `docs/modules/aggregators.html#order-across-two-dimensions` | Unordered. Hail 2 promises no order for `collect` at all (read: `hail/python/hail/expr/aggregators/aggregators.py:516`). |
| `docs/modules/distributed.html#sort-across-tasks` | One task merges, as now. Ranges from sampled split points are what we do when that is too slow. |
| `docs/modules/frames.html#index-field-physical-form` | An error that names the form, since nothing produces it. |
| `docs/modules/functions.html#other-lookups` | They raise, as in Hail 2. `dict.get` is there for a user who wants `NA`. |
| `docs/modules/hail2.html#missing-keys` | Exactly as in Hail 2, since scripts are to keep working. |
| `docs/modules/hail-python.html#python-tests-backend` | Both, where the model is fast enough. |
| `docs/topics/code-structure.html#not-placed` | A format is a source or a sink behind the interface of `storage`. A method that is one action is Python, unless it needs something the bridge does not offer. |
| `docs/topics/continuous-dimensions.html#joining-genomes` | A VDS records the part of the genome it covers. For one from Hail 2 the sink raises on an overlap. |
| `docs/topics/continuous-dimensions.html#what-covered-stores` | `covered` means that a reference block covers the locus. The sidecar records something else, so it gets another name and does not serve `covered`. |
| `docs/modules/frames.html#lookup-into-unique-keys` | Only a unique key. First check that `lower` gets one pass over the table from it, with the aggregator `first`. |

For each, rewrite the block as a decision, with what would reverse it.
What a decision asks of the format goes in `issues/write-the-format-pages.md`.

## Done when

None of the ten is open, or what one still waits for is on its block.
