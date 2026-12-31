# Epic: present the design to the Hail team

This is the plan until Tuesday 5 January 2027. It goes before `issues/epic-core-design.md`, which continues afterwards.
Like that epic, it holds only the order of the work and the reasons for it.

## The goal

- **Monday 4 January, a few minutes:** what this project is, a few headline points, and benchmark results that make people want to hear more.
- **Tuesday 5 January, one to two hours:** a talk through the design, with little or no running of code.

By then we want:

1. as many risks and open decisions settled as possible, and a clear answer for each one that is not;
2. a fair comparison with Hail 2, on more pipelines and on a server;
3. pages that a new reader can start from, and slides that can be used again to introduce people to the project.

## Why the order differs from the core epic

The core epic starts with alleles, which changes `frames`, `schedule` and `lower`.
The risk that comes first on `docs/topics/risks.html`, that the choices of `schedule` have not been run, can be tested with hand-written plans that leave those modules alone.
So can Vortex.
Both also decide more of what we can say about the design.

## The work

1. **Quick decisions:** `issues/close-the-quick-decisions.md`.
   One sitting closes most of the open decisions.
2. **The loop order:** `issues/full-width-or-blocked.md`, steps 1 to 3.
   Building the second order, or taking it out of the design, can wait until after Tuesday.
3. **Vortex:** `issues/vortex-in-the-prototype.md`, steps 1 to 3.
   It stops on Friday evening, however far it is. What does not work yet is a result too.
4. **Comparisons with Hail 2:** `issues/more-comparisons-with-hail-2.md`, then `issues/benchmarks-on-a-server.md`.
   Monday depends on these.
5. **What the team will ask about:** `issues/error-values.md`, steps 1 to 3 and 7, and `issues/random-numbers.md`, steps 1 to 4.
   A design on the pages is enough, without code.
6. **Pages:** `issues/revise-pages-for-the-frame-ir.md`, with `issues/name-the-optimizations.md`.
7. **Slides, and a way in for a new reader:** `issues/introduce-the-design.md`.

## If there is time

Each of these can be dropped without harm to the two talks.

- `issues/recheck-datafusion-citations.md`, which needs little attention and can run beside other work.
- `issues/group-the-lines-of-a-statement.md`, then step 1 of `issues/alleles-as-a-dimension.md`.
  This is the only change to the core code, so it is made on a branch, and merged only when a step is complete.
- `issues/sketch-local-fallbacks.md` and `issues/two-contract-fixes.md`.

## By day

| Day | Work |
| --- | --- |
| Thursday 31 December | Quick decisions. The loop order. Whether Vortex builds with our releases. |
| Friday | The comparison with Vortex. The new comparisons with Hail 2, on this machine. Error values and random numbers. |
| Saturday | The runs on a server. The outdated pages. An outline of Tuesday's talk. |
| Sunday | The final numbers, and Monday's slides. Then what is under "If there is time". |
| Monday | The short talk. Tuesday's slides, and a rehearsal. No changes to the code. |

A benchmark needs a machine with nothing else running, so it cannot overlap with builds or tests on the same one.

## Presented as open

We say what each of these is and why it can wait:

- running against an object store, and on a cluster (`docs/topics/risks.html`);
- alleles as a dimension, as far as it is not done;
- the gVCF combiner (`docs/topics/combiner.html`);
- filters as weights (`issues/weights-step-in-restrict.md`), and the audit of Hail's methods (`issues/audit-guards-in-hail-methods.md`);
- scheduling an action in steps (`docs/modules/schedule.html#schedule-in-steps-decision`);
- a Python library not bound to Hail 2 (`docs/modules/hail-python.html#python-surface`), and who the first users are, which are questions for the team.

## Done when

Both talks have been given.
What the team asked or objected to is then an issue or an open decision, the core epic has the order that follows from it, and this file is deleted.
