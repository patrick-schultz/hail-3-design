# Epic: solidify the core design

This is the top-level plan. It holds the order of the work and the reasons for it; the work itself is in the issues it links.

## The goal

Every part of the core design has run in the prototype at least once, and the questions that cut across modules are settled.
Only then do we decide what to deliver to users first.

The prototype runs dense pipelines, with lookups in tables and groups of rows, dense calls from a VDS, and a relatedness matrix, also in blocks (`docs/topics/code-structure.html#built`).
The parts that have not run and are most likely to change the design are sparse entries and storage, so they come first, after the notation they are written in.

## Phase 1: prove the design

First look at the design as a whole again, starting from `docs/topics/risks.html`, now that a matrix product has run in blocks: do we still believe in it?
Settle there which pipeline step 2 builds.

Then, in order. Each step adds as few new parts as it can, so that a failure points at one of them.

1. **The notation, and a parser for it:** `issues/revise-ir-notation-and-parser.md`.
   It is several pieces of work: the rename of `compact`, the printer, the parser and the pages. Give each an issue of its own first.
   This comes first so that the next two steps are written in it.
   - Would change the design: `lower` needing something that the printed form does not say (`docs/modules/lower.html#function-of-the-ir-alone`).
2. **Entries that stay sparse:** `issues/sparse-entries-in-the-prototype.md`.
   The prototype reads a VDS only to make dense calls, so sparse lists, fills and inputs that may be missing have not run.
   - Would change the design: `lower` not following from the statement and the layouts of its inputs (`docs/modules/lower.html#risks`).
3. **The storage format:** `issues/write-the-format-pages.md` and `issues/vortex-in-the-prototype.md`.
   This comes last because the steps before it show what the format has to support.
   Then tune the matrix product, whose best box and tile depend on how fast tiles load: experiments 3 and 8 of `issues/run-the-first-experiments.md`.
   - Would change the design: Vortex not giving the scans what they need (`docs/modules/storage.html#zipped-scan`).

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
