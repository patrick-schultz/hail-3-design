# Store the prototype's datasets in Vortex

## The problem

The design stores a dataset as Vortex files, and the prototype writes Parquet unless it is asked for Vortex (`docs/modules/storage.html#first-format`).
On a local disk its dense pipelines take a fifth to a quarter of the time on Vortex (`docs/modules/engine.html#against-hail-2`).
Nothing has run against an object store or on x86, and a VDS has the same rows in Vortex as in Parquet.

The format itself is designed in `issues/write-the-format-pages.md`. This issue builds enough of it to test the choice, and the two are worked on together.

## Steps

1. Use what Vortex can do and Parquet cannot (`docs/modules/storage.html#vortex`).
   - Store the calls and blocks of a VDS as lists, which it reads faster than rows, and leave out `PackExec`.
     Then run `benchmarks/vds_methods` and `benchmarks/dense_calls` on it.
   - A filter that Vortex cannot evaluate is applied after every column is decoded.
     Add rules for the functions that filters on row fields use, or find the rows first and give the scan those.
2. Run `benchmarks/vortex` on an object store, or a local server for one that adds the delay of a request, with the exchanges between workers there too.
   Count the requests, and say where many small ones cost more than the work (`docs/topics/risks.html`).
   Choose the size of a piece, and how many are read ahead, which sets how much memory a scan holds.
3. Run it on x86, with `issues/benchmarks-on-a-server.md`.
4. Try what Vortex has and does not turn on: its second scan (`scan_v2`), and projections in the scan (`projection_pushdown`).

## Done when

- Vortex is what the prototype writes by default, or the reason to stay with Parquet is a decision on `docs/modules/storage.html`.
- The comparison is on `docs/modules/storage.html`, with the releases of both, and on a local disk and an object store.
