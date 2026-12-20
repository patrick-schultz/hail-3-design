# Hail 3 design

The design of Hail 3: Hail Query rebuilt on DataFusion.

The design has two halves that are worked out together:

- **the storage format**: what is on disk, and why;
- **the compute modules**: the code that plans and runs queries over it.

This repo holds documents only. The code is expected to land in the main Hail repo.

## Reading

Clone the repo and open `docs/index.html` in a browser.

| Path | What it is |
| --- | --- |
| `docs/index.html` | The overview: the core idea, how the code is divided, and links to everything else. |
| `docs/modules/` | One page per module: what it holds, its interface, contract and suite, the design detail, risks and decisions. |
| `docs/topics/` | Content that spans modules: run groups, walkthroughs, physical planning, optimizations, risks. |
| `docs/glossary.html` | The design's terms. |
| `docs/background/` | The storage design and the requirements the design is checked against. |

## Status

Nothing here is built. Still to do in the docs:

1. Rewrite the storage documents in `docs/background/` as storage format pages under `docs/format/`. They predate the layout design, and the two have not been reconciled.
2. On each module page, sketch the local fallback for each risk of the form "this assumption may not hold".
3. Give the optional optimizations descriptive names in place of "Opt 1" to "Opt 9".
4. Gather the semantic statements (presence, fills, run groups, aggregator laws) onto the `model` page as its specification. Today they sit with the modules that implement them.

`AGENTS.md` has the conventions the pages follow.

## Relation to datafusion-sandbox

`hail-is/datafusion-sandbox` was the place to experiment and learn.
This design starts fresh from what was learned there. Where the two disagree, this repo is the design.
