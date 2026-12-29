# Epic: solidify the core design

This is the top-level plan. It holds the order of the work and the reasons for it; the work itself is in the issues it links.

## The goal

Every part of the core design has run in the prototype at least once, and the questions that cut across modules are settled.
Only then do we decide what to deliver to users first.

The prototype runs dense pipelines, with lookups in tables and groups of rows, dense calls from a VDS, and a relatedness matrix, also in blocks (`docs/topics/code-structure.html#built`).
The parts that have not run and are most likely to change the design are sparse entries, ragged dimensions, a choice between loop orders, and storage, so they come first.

## Phase 1: prove the design

In order. Each step adds as few new parts as it can, so that a failure points at one of them.

1. **Entries that stay sparse:** `issues/align-inputs-in-one-module.md`, then `issues/sparse-entries-in-the-prototype.md`.
   The prototype runs `hl.vds.sample_qc` and `hl.vds.interval_coverage`. They give what Hail 2 gives, faster (`docs/modules/engine.html#sparse-against-hail-2`). What is left is to put what depends on a layout in one module, which closes an open decision, and to bring pages up to date.
   - Would change the design: `lower` not following from the statement and the layouts of its inputs (`docs/modules/lower.html#risks`).
2. **Alleles as a dimension:** `issues/alleles-as-a-dimension.md`.
   This is the first ragged dimension that is not the places in a block.
   It comes after the sparse entries, so that each step adds one new kind of level, and before storage, because it decides what a VDS stores for `LA`.
   - Would change the design: a call that cannot stay one number, or that is much slower to go through as two alleles.
3. **No choice left in `lower`:** `issues/make-lower-local.md`.
   `lower` still makes three choices of its own, such as the size of a batch.
   It comes before the second loop order, which gives `schedule` its first real choice, so that by then every choice has one place.
   - Would change the design: a choice that cannot be written as a mark on the scheduled frames.
4. **A second loop order:** `issues/full-width-or-blocked.md`.
   `schedule` has had nothing to choose so far, and this is its first choice.
   It comes before storage because it decides whether dense entries are stored in column blocks.
   - Would change the design: the blocked order not being worth it, which leaves one order (`docs/modules/schedule.html#risks`).
5. **The storage format:** `issues/write-the-format-pages.md` and `issues/vortex-in-the-prototype.md`.
   This comes last because the steps before it show what the format has to support.
   It is measured on an object store too, where nothing has run yet.
   Then tune the matrix product, whose best box and tile depend on how fast tiles load: the experiments on the shape of its boxes and on the smallest form of its input, in `issues/run-the-first-experiments.md`.
   - Would change the design: Vortex not giving the scans what they need (`docs/modules/storage.html#zipped-scan`), or an object store making small reads too slow (`docs/topics/risks.html`).

## Phase 2: settle what cuts across modules

1. **Error values:** `issues/error-values.md`. They change every function that can raise.
2. **Random numbers:** `issues/random-numbers.md`. They may add a rule to every dimension constructor.

Neither waits for phase 1 to finish, but both come before the breadth below, which would otherwise be written twice.

## Then: choose the first release

Decide who the first users are and what they need.
A full replacement of the Hail 2 backend and something narrower, such as QC from a VDS, need very different amounts of the work below.

## Not committed

What follows depends on that choice, so it is not planned here:

- **Breadth:** functions, aggregators, types, the methods of the Python library, import and export, the VDS combiner.
- **Operation:** cloud storage, a cluster, memory limits, and moving the code to the Hail repo.

## Other issues

An issue not named here fits in wherever it helps, and blocks no step.

## Done when

Phases 1 and 2 are done, and the choice of a first release is made and has a plan of its own.
