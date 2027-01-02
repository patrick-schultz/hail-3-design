# Epic: solidify the core design

This is the top-level plan. It holds the order of the work and the reasons for it; the work itself is in the issues it links.
Until 5 January 2027, `issues/epic-first-presentation.md` goes first.
The rest of `issues/rewrite-the-docs-as-a-guide.md` is done beside the other work, one page or module at a time.

## The goal

Every part of the core design has run in the prototype at least once, and the questions that cut across modules are settled.
Only then do we decide what to deliver to users first.

The prototype runs dense pipelines, with lookups in tables and groups of rows, dense calls from a VDS, two methods on entries that stay sparse, and a relatedness matrix, also in blocks (`docs/topics/code-structure.html#built`).
The parts that have not run and are most likely to change the design are ragged dimensions, a choice between loop orders, and storage, so they come first.

## Phase 1: prove the design

In order. Each step adds as few new parts as it can, so that a failure points at one of them.

1. **Alleles as a dimension:** `issues/group-the-lines-of-a-statement.md`, then `issues/alleles-as-a-dimension.md`.
   This is the first ragged dimension that is not the places in a block.
   It comes before storage, because it decides what a VDS stores for `LA`.
   - Would change the design: a fast way to go through the alleles of a call that `lower` cannot recognise from the statement and its headers.
2. **No choice left in `lower`:** `issues/make-lower-local.md`.
   `lower` still makes three choices of its own, such as the size of a batch.
   It comes before boxes cut along the columns, which give `schedule` its first real choice, so that by then every choice has one place.
   - Would change the design: a choice that cannot be written as a mark on the scheduled frames.
3. **Boxes cut along the columns:** `issues/full-width-or-blocked.md`.
   `schedule` has had nothing to choose so far, and this is its first choice.
   It comes before storage because it decides the default size of the column blocks and how they are packed into files.
   - Would change the defaults, and not the design: column blocks making plans that need whole rows much slower to read (`docs/modules/schedule.html#why-cut-the-columns`).
4. **The storage format:** `issues/write-the-format-pages.md` and `issues/vortex-in-the-prototype.md`.
   This comes last because the steps before it show what the format has to support.
   It is measured on an object store too, where nothing has run yet.
   Then tune the matrix product, whose best box and tile depend on how fast tiles load: the experiments on the shape of its boxes and on the smallest form of its input, in `issues/run-the-first-experiments.md`.
   - Would change the design: Vortex not giving the scans what they need (`docs/modules/storage.html#zipped-scan`), or an object store making small reads too slow (`docs/topics/risks.html`).

## Phase 2: settle what cuts across modules

1. **Error values:** `issues/error-values.md`. They are designed, and building them changes every function that can fail.
2. **Random numbers:** `issues/build-random-functions.md`. The design is settled.

Neither waits for phase 1 to finish, but both come before the breadth below, which would otherwise be written twice.

## Then: choose the first release

Decide who the first users are and what they need.
A full replacement of the Hail 2 backend and something narrower, such as QC from a VDS, need very different amounts of the work below.

## Not committed

What follows depends on that choice, so it is not planned here:

- **Breadth:** functions, aggregators, types, the methods of the Python library, import and export, the VDS combiner.
  The operations of BlockMatrix first need `issues/track-required-fields.md`.
- **Operation:** cloud storage, a cluster, memory limits, and moving the code to the Hail repo.

## Other issues

An issue not named here fits in wherever it helps, and blocks no step.

## Done when

Phases 1 and 2 are done, and the choice of a first release is made and has a plan of its own.
