# Rewrite the docs as a guide, and move the reference into the Rust docs

## The problem

The docs were written as one page for each module, with the topics that span modules beside them.
A reader who wants to understand an idea has to put it together from the interface, contract and decisions of several modules.
Much of each module page repeats what the code says, or sketches an interface that the code has since left behind.

## The result

- **A guide** under `docs/`, in the sections that the `dev-docs` skill names, for a Hail developer who knows Hail 2 and not DataFusion, Rust or our terms.
- **The Rust docs** hold each module's interface, contract and algorithm. The module pages are then gone.
- **"Planned"** holds what is designed and not built. A page it would change has one sentence and a link.

## The pages

The main pages of each section, and where their content is now.
Every page is written by the steps of the `dev-docs` skill, and its outline is agreed first.

| Section | Pages | From |
| --- | --- | --- |
| Start here | The overview, one query, the glossary | Written |
| The ideas | Fields, dimensions and frames; dense, sparse and run layouts | Written |
| The ideas | Blocks (a stub); how a VDS works; the notation | `docs/topics/blocks.html`, `docs/topics/continuous-dimensions.html`, `docs/topics/run-groups.html`, `docs/topics/notation.html` |
| How a query runs | From frames to a plan; how work is split and scheduled; what DataFusion does; running on workers; how we know a result is right | `docs/modules/restrict.html`, `docs/modules/schedule.html`, `docs/modules/lower.html`, `docs/topics/datafusion-delegation.html`, `docs/topics/physical-planning.html`, `docs/modules/distributed.html`, `docs/modules/model.html`, `docs/topics/walkthroughs.html` |
| For Hail 2 users | What stays the same; what differs: failures, random numbers, filtered entries, overflow | `docs/modules/hail2.html`, `docs/modules/hail-python.html`, `docs/modules/expr.html`, `docs/topics/random-numbers.html` |
| Evidence | One page of performance; one page of risks and open decisions | `docs/modules/engine.html`, `docs/modules/schedule.html`, `docs/topics/risks.html` |
| Going deeper | Matrix products; statistical methods; reordering a dataset; why the frame language is this way; why layouts are this way; the algebra of fields; prior art | The topic pages of those names |
| Planned | Optimizations, each by its name; alleles as a dimension (a stub); the combiner; the storage format | `docs/topics/alleles-as-a-dimension.html`, `docs/topics/optimizations.html`, `docs/topics/nested-aggregator-fast-paths.html`, `docs/topics/combiner.html`, `docs/modules/storage.html` |

## Steps

1. Before the talk of 5 January 2027: the rest of "The ideas" and "Evidence", the main page of "How a query runs", and the three outdated pages (`docs/topics/run-groups.html`, `docs/topics/build-inventory.html`, `docs/topics/optimizations.html`).
2. The remaining pages of the guide, in the order of the table.
3. The module pages, one at a time, starting with a module that changes little. Move what only that page says into the module's Rust docs or the guide, repoint the links to it, and delete it.
4. Publish the Rust docs next to the guide. This needs a workflow on GitHub, because the site is now served from the files in the repo.

`docs/index.html#where-to-read-next` lists the pages by section. Keep its links right with each page, and rework it as a whole once the pages of step 2 are done.

## Done when

`docs/modules/` is gone, every page of the guide is in a section, and the Rust docs are online.
