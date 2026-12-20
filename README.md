# Hail 3 design

The design of Hail 3: Hail Query rebuilt on DataFusion.

The design has two halves that are worked out together:

- **the storage format**: what is on disk, and why;
- **the compute modules**: the code that plans and runs queries over it.

This repo holds documents only. The code is expected to land in the main Hail repo.

## Reading

Clone the repo and open the pages in a browser.

| Document | What it is |
| --- | --- |
| `docs/hail-3-ir-datafusion-proposal.html` | The design: layouts, the IR, aggregators, run groups, lowering, distributed execution, optional optimizations. |
| `docs/hail-3-module-structure.md` | The modules, their dependencies, and each module's interface, contract and suite. |
| `docs/hail-3-nested-aggregator-fast-paths.html` | A deep dive on one optional optimization: fast paths for nested aggregators. |
| `docs/background/` | The storage design and the requirements the design is checked against. |

## Status

The documents above were imported whole. Still to do, in order:

1. Split the design into an overview, one page per module, and a few cross-cutting pages. This is a reorganization: the design does not change.
2. Rewrite the storage documents in `docs/background/` as storage format pages. They predate the layout design, and the two have not been reconciled.
3. On each module page, sketch the local fallback for each risk of the form "this assumption may not hold".
4. Give the optional optimizations descriptive names in place of "Opt 1" to "Opt 9".

`AGENTS.md` has the conventions the pages follow.

## Relation to datafusion-sandbox

`hail-is/datafusion-sandbox` was the place to experiment and learn.
This design starts fresh from what was learned there. Where the two disagree, this repo is the design.
