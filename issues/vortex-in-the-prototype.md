# Store the prototype's datasets in Vortex

## The problem

The design stores a dataset as Vortex files, and the prototype uses plain Parquet (`docs/modules/storage.html#first-format`).
Nothing has yet shown that Vortex's scan does what the design asks of it.

The format itself is designed in `issues/write-the-format-pages.md`. This issue builds enough of it to test the choice, and the two are worked on together.

## Steps

1. Check that Vortex's DataFusion integration works with the DataFusion release we use, and that its plans can be sent to workers.
2. Check what its scan does with each thing we rely on: pruning columns, filtering rows before their entries are decoded, reading part of a list, sorted output, partitions we choose, and one tile as one value.
3. Store a dense MatrixTable, a VDS and the tiles of a product, and compare size, scan time and memory with the Parquet the prototype has by then.
   Store the calls and the reference blocks of a VDS both as rows and as Vortex's own lists.
   Parquet reads rows faster (`docs/modules/storage.html#rows-as-lists`), and a scan can return lists from either, so this decides only what a Vortex file holds.
   `benchmarks/placement` has the plans and the data.
4. Run the same on an object store, or a local server for one that adds the delay of a request, with the exchanges between workers there too.
   Count the requests, and say where many small ones cost more than the work (`docs/topics/risks.html`).
5. Put it behind the interface of `storage`, so that no other module changes.

## Done when

- The prototype's pipelines run on Vortex files, or the reason to stay with Parquet is a decision on `docs/modules/storage.html`.
- The comparison is on `docs/modules/storage.html`, with the releases of both, and on a local disk and an object store.
