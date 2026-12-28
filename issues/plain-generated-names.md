# Give generated fields names that are plain identifiers

## The problem

Two names that the passes make have spaces in them, so that they cannot be a user's field: `the entry exists`, which `to_dense_mt` adds (`docs/modules/hail2.html#entry-filtering`), and `key 0`, in the frame that a scheduled Lookup means.
Both print in the IR, where a name with a space cannot be read back.
The space also promises less than it seems to, because a Hail field can have any name.
`schedule` already has a way that is always right: take a plain name, and add a number if a field has it.

The columns that a layout and `lower` name with a space are not fields, and never print. They stay.

## Steps

1. Name the field of existing entries `exists`, and the asked fields `key_0`, `key_1`, with a number added where a field of the frame has that name.
2. State on `docs/modules/frames.html` that a pass never makes a field whose name is not a plain identifier.

## Done when

- No field that a pass makes has a name with a space, and a user's field called `exists` still works, by a test in the suite of `docs/modules/hail2.html`.
