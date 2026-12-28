# Run a pipeline on entries that stay sparse

## The problem

The prototype reads a VDS only to make dense calls from it, strip by strip.
So a large part of the design has not run (`docs/modules/lower.html#risks`):

- lists of the entries that are stored, and aligning two of them (`docs/modules/fibers.html`, `docs/modules/combine.html#aligning-nested`);
- what a missing row reads as, and which inputs may be missing (`docs/modules/combine.html#fills-and-the-one-rule-for-combining`);
- the joins that follow from these.

## A proposal

Quality control of the samples on the variant data of a VDS, without making it dense: per sample, the number of calls, the call types, and the mean depth of the alternate allele.
The last reads `LAD` at the alleles in `LGT`, so an entry has a list of its own.
It needs no join of two sparse inputs.
A second pipeline that has one, such as the share of reference depth in the depth of a call, can follow once the first runs.

The review of the design that begins phase 1 settles which pipelines to build (`issues/epic-core-design.md`).

## Steps

1. Choose the pipelines, and write each as unscheduled and as scheduled frames.
2. Build what they need of `fibers` and `combine`, with their suites against the model.
3. Schedule and lower them. Record each place where the plan did not follow from the printed statement.
4. Compare the results with Hail 2's, and the time with a plain loop.

## Done when

- The pipelines give what the model and Hail 2 give, in one process and on workers.
- `docs/modules/lower.html#risks` says which sparse forms hold.
