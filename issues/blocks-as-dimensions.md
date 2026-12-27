# Make a block and the places in it two dimensions

## The problem

The design's notation treats a blocked dimension as a pair: `row = (st, r)`, a strip and a place in it.
On that reading `st` and `r` are ordinary dimensions, `r` is ragged in `st`, and the only other fact is the bijection from the pairs to the rows, which erasure uses.
The semantics of a scheduled frame then never mentions a block.

The code models it another way (`docs/modules/layout.html#coordinates`):

- A strip is a column that is not a dimension. `Coord::Block` says that the variables after it tell where a row is without it, the roles of a field leave it out, and erasure drops its variable.
- One dimension has two numberings. In the first bracket `row` is the number of the row in the dataset, and in a list under a strip it is the place in the strip, `Coord::InBlock`.
- Whether a list has the places of one block is a property of each field, `Level::InBlock`, which a statement derives and a frame alone cannot show.
  With two roles of one dimension under a block, `[cb] {x[s, s2]}`, nothing in the frame says which of them is inside the block.
- A strip of stored tiles is the next rows that a partition computes, and not a range of row numbers (`docs/topics/matrix-products.html#how-tiles-are-stored`).
  It is a block that no coordinate falls in, so it already does not fit `Coord::Block`.

## The model

These are settled, and the steps build them.

### Ragged roles

- **A ragged structure is one index field that keeps order,** from a flat dimension to an outer one.
  A coordinate of the flat dimension is then also a pair: an outer coordinate, and its place among those that the field sends there.
  Places are a dimension, and a role over it is ragged.
- **A grid is such an index field that storage or the schedule chose.**
  The flat dimension is the one it cuts, the outer one has its blocks, and the field is "block of".
  The elements of an array under their parent and the ties under a key have the same structure.
  This issue leaves them as they are, and records the uniform treatment as an open decision.
- **A frame records, for each ragged role, the roles its extent depends on,** as a list.
  For a place in a block the list has one role, the block role.
  In a blocked product, `[cb, cb2] {x[c, c2]}`, both nested roles are over the places of one grid, and each depends on its own block role.
- **Three rules check the record.**
  - In a frame, the roles a ragged role depends on are in the same frame and outside it in storage order.
    A block role is also top-level, which is a rule about grids and not about ragged roles.
  - In a statement, variables carry the dependency, and each read binds roles to variables consistently with it.
  - An output that keeps a ragged variable keeps what it depends on, unless it writes the flat dimension.

### Grids

- **A grid is identified by its index field,** and a block dimension can belong to several grids.
  The rows and the genome of a VDS are two grids over one strip dimension.
- **A filter of a blocked frame keeps the block dimension** and makes a new place dimension and a new flat one.
  Frames with the same block dimension combine block by block, and frames with the same grid combine place by place.
- **Pairs in the order of block, then place, are in the order of the flat dimension.**
  This is the fact that "block of" keeps order, and no more.
  So a grid comes from another only through an index field that keeps order.
  After a sort of the columns the schedule packs them at full width, or moves entries between column blocks.
- **A full-width list has no grid.**
  Its variable is over the flat dimension, so `c` in `E[r][c]` and in `E[r, cb][c]` are over different dimensions, and going between them is written.
- **The places of a continuous dimension are its loci.**
  The place dimension of the genome's grid is continuous, with the strip's interval as its extent, and nothing is numbered again.

### Erasure

- **A pair erases to the flat coordinate,** through the grid's bijection.
- **A block variable without its place variable erases to a reduction through "block of",** as a Group does.
  So the block dimension is one that an unscheduled frame can be over, made by a constructor in `frames` that only erasure and `schedule` call.
  The place dimension is in scheduled frames only.

### Entering and leaving a block

- **Entering is a kind of frame,** a read of strips or a store of tiles, which also makes the block and place dimensions.
  A gather through a stored bijection could enter one later.
- **Leaving is a write through the bijection,** `D[V.row[st, r]][c] = …`, and has no other form.
  The block column is never dropped by a rule.
- **The bijection is a field of the frame.**
  A read of strips makes it, under a name that the caller gives, as `compact` names its index field.
  It takes no column when the place is stored as the number in the flat dimension.

### Counted strips

- **The frame that stores the tiles makes the grid.**
  Its bijection is a field only if the numbers of the rows are stored, so a statement that needs it and has none names a field that is not there.
- **A frame over a counted block dimension has a value that depends on the run.**
  It is allowed only where the results of the action no longer have that dimension.
- **The law:** the results are the same for every split that keeps order.
  The model takes the split as an input, and the generator picks any.
- Strips are numbered in the order of the rows only if the partitions of the input are ranges of rows in order *(checked: `crates/exec/src/df_ext/tiles.rs:479`)*.

### Coordinates

`Coord` says how a coordinate is stored, and nothing else.
A place is stored as its place in the block, or as its number in the flat dimension, either with the gaps that a filter leaves.
A run is stored in the loci of the dataset, clipped at the edges of its block.
A variable stored two ways in the inputs of one statement stays an error.

## Not in this issue

- Which coordinates are in each block, beyond what `ReadStrips` and `Tiles` hold now. Cutting boxes needs it.
- Arrays and ties as ragged roles.
- The printed syntax, which `issues/revise-ir-notation-and-parser.md` decides. Here a frame prints the dependency in `Debug` as `r in st`.

## Steps

Three commits, each with every suite passing.

1. **Beside the old model.**
   - Assert the displayed plans of the dense calls of `docs/topics/walkthroughs.html#canary-2-standardize` and of the stored tiles, where the tests in `crates/exec/src/tests/` do not already.
   - Add the grid as an index field with its block and place dimensions, and the constructor in `frames` for the block dimension and "block of".
2. **Statements and erasure on the new dimensions.**
   - Make the block variable and the place variable of a scheduled statement ordinary variables over those two dimensions.
   - Add the record of what each ragged role depends on, and the three rules.
   - Erase a pair through the bijection, and a lone block variable through "block of".
   - Make the bijection a field of a read of strips, and leave a block only by writing through it.
   - Add the number in the flat dimension as a way to store a place.
   - Add the law for counted strips to the suite.
   - Check that the meaning of every scheduled frame the prototype builds is unchanged, with the suites of `docs/modules/frames.html` and `docs/modules/schedule.html`.
3. **Remove the old model, and rewrite the pages.**
   - Remove `Coord::Block`, `Coord::InBlock`, `Level::InBlock` and the field's list of roles that are in a block.
     `docs/modules/lower.html` reads the grid where it read them.
   - `docs/modules/frames.html`: what ragged means, the block dimension among the dimensions that are the same wherever they appear, and an open decision that ties and the elements of an array use the same structure.
   - `docs/modules/layout.html`: the coordinates and levels, the grid as an index field, and a decision, "A block and its places are two dimensions".
     Its alternative is a block as a column that is not a dimension, and `lower` needing a rule that names a block would reverse it.
   - `docs/modules/schedule.html`: the several numberings of one dimension at `#packed-dimensions`, which become ways to store a coordinate, and the law for counted strips in the suite.
   - `docs/topics/matrix-products.html#strips-are-counted`: that the result does not depend on the split is now checked.
   - `docs/modules/model.html#one-model-or-two`: what erasing a block variable alone gives.
   - `docs/glossary.html`: check the entries for grid, block, place and ragged against the code.

## Done when

- A scheduled frame with blocks type-checks and erases with no rule that names a block, only two dimensions and a grid.
- A frame records, for each ragged role, the roles that its extent depends on, and no field has a property that names a block.
- The dense calls of `docs/topics/walkthroughs.html#canary-2-standardize` and the stored tiles lower to the plans they lower to now, by the assertions of the first commit.
- The suite fails when a product is made to depend on which strip a row is in.
