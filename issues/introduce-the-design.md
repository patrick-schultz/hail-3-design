# Write slides and a way in for new readers

## The problem

The pages are more than 100,000 words, and nothing between `docs/index.html` and the full pages introduces the design.
There are two talks to give (`issues/epic-first-presentation.md`), and the material should serve later readers too.

## The short talk

A few minutes, in three to five slides:

- what stays the same for a user, and what is replaced;
- the benchmark results, as one or two charts, with the machine and the data stated;
- the one idea: a dataset is fields over dimensions, and dense, sparse and run-length data differ only in layout;
- what Tuesday is about.

## The long talk

One to two hours, mostly on the design.
It follows one pipeline from Python to its plan, and brings in each idea where the pipeline needs it:

1. Why a new backend, and why an IR of our own above DataFusion.
2. Fields, dimensions and frames, with a MatrixTable as four of them.
3. The index statement: an annotation, an aggregation and a filter in the same form.
4. A VDS: reference data on a continuous dimension, and why it needs no operations of its own.
5. From frames to a plan: `restrict`, `schedule`, `lower`, and what DataFusion does.
6. How we know it is right: the model, and the laws tested against it.
7. What was measured, against Hail 2 and against loops.
8. What we do not know yet that could change the design, what is not built, and what we want from the team.

Leave a third of the time for questions.
Parts 4 and 6 can be cut if it runs long.

## Steps

1. Agree on the outline and on the pipeline.
2. Write the slides as HTML in a new `slides` directory in the docs, with the shared stylesheet and figures in SVG, so that they stay next to the pages and the same checks run on them.
3. Link the slides from `docs/index.html`, and make its reading order one for a new member of the team.
   Correct what the overview and the readme say is built and measured.
4. Follow the readme's instructions in a new clone, and fix what fails.

## Done when

Someone who knows Hail 2 can go from the overview to the slides to Canary 1 (`docs/topics/walkthroughs.html#canary-1-chained-multi-dimension-qc`) without help.
