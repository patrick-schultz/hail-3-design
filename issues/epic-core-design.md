# Epic: solidify the core design

This is the top-level plan. It holds the order of the work and the reasons for it; the work itself is in the issues it links.

## The goal

Every part of the core design has run in the prototype at least once, and the questions that cut across modules are settled.
Only then do we decide what to deliver to users first.

The prototype runs dense pipelines without joins (`docs/topics/code-structure.html#built`).
The parts most likely to change the design are joins, sparse data, products and storage, so they come first.

## Phase 1: prove the design

In order. Each step adds as few new parts as it can, so that a failure points at one of them.

1. **Compare with Hail 2**, on the dense pipelines the prototype already runs.
   This is experiment 1 of `issues/run-the-first-experiments.md`.
   It is cheap, and a bad result would change every step after it.
   - Would change the design: a pipeline slower than Hail 2 for a reason that is not local to a kernel or the file format.
2. **Joins on dense data:** `issues/dense-joins-in-the-prototype.md`.
   This tests whether `lower` stays mechanical, without sparse data in the way, and brings the first exchange that repartitions.
   - Would change the design: a join that cannot be read off the scheduled frame (`docs/modules/lower.html#joins-are-visible`).
3. **Dense calls from a VDS:** `issues/dense-calls-from-a-vds.md`.
   This tests sparse layouts, continuous dimensions, and statements with several branches.
   - Would change the design: a form that needs a node of its own, or a plan much slower than a hand-written sweep.
4. **A matrix product:** `issues/matrix-product-in-the-prototype.md`.
   This tests blocks, boxes and tiles.
   - Would change the design: DataFusion's aggregates or exchanges not coping with tiles as values.
5. **The storage format:** `issues/write-the-format-pages.md` and `issues/vortex-in-the-prototype.md`.
   This comes last because steps 3 and 4 show what the format has to support.
   - Would change the design: Vortex not giving the scans what they need (`docs/modules/storage.html#zipped-scan`).

After step 4, look at the design as a whole again, starting from `docs/topics/risks.html`: do we still believe in it?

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
