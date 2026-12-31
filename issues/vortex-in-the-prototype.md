# Store the prototype's datasets in Vortex

## The problem

The design stores a dataset as Vortex files, and the prototype uses plain Parquet (`docs/modules/storage.html#first-format`).
Hand-written plans on a local disk read Vortex faster than Parquet, about four times for dense entries (`docs/modules/storage.html#vortex`).
The prototype's own pipelines have not run on it, and nothing has run against an object store.

The format itself is designed in `issues/write-the-format-pages.md`. This issue builds enough of it to test the choice, and the two are worked on together.

## Steps

1. Put it behind the interface of `storage`, so that no other module changes, and run the pipelines of `benchmarks/hail2` on it.
   - `write` and `files` in `crates/exec/src/storage.rs` choose the format, and `dataset.json` names it.
   - The codec of `benchmarks/vortex` moves to `crates/exec/src/df_ext/codec.rs`.
   - `RangesExec` gives a scan its range as a filter only if the scan is of Parquet.
     Without that, a file with a cut in it is read in full for both sides.
     `FileSource::try_pushdown_filters` would do it for any format.
   - A filter that Vortex cannot evaluate is applied after every column is decoded.
     Add rules for the functions that filters on row fields use, or find the rows first and give the scan those.
   - Test on more than one piece that a scan gives rows in order, because Vortex does so only when the scan declares it.
   - Decide whether Vortex is a feature of the crate, because it is many more crates to build.
2. Run `benchmarks/vortex` on an object store, or a local server for one that adds the delay of a request, with the exchanges between workers there too.
   Count the requests, and say where many small ones cost more than the work (`docs/topics/risks.html`).
   Choose the size of a piece, and how many are read ahead, which sets how much memory a scan holds.
3. Run it on x86, with `issues/benchmarks-on-a-server.md`.
4. Try what Vortex has and does not turn on: its second scan (`scan_v2`), and projections in the scan (`projection_pushdown`).

## Done when

- The prototype's pipelines run on Vortex files, or the reason to stay with Parquet is a decision on `docs/modules/storage.html`.
- The comparison is on `docs/modules/storage.html`, with the releases of both, and on a local disk and an object store.
