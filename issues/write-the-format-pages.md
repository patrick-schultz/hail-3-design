# Write the format pages

The storage design is still in `docs/background/`: `mt-vds-memory-hierarchy-storage.html` and `columnar-format-evolution-proposal.md`.
Both predate the layout design, and the two have not been reconciled.
No format page exists yet.

To do:

1. List where the storage documents and `docs/modules/layout.html` disagree: names, levels, placements, sidecars.
2. Write the format pages, one per file under a new `format` directory in the docs: what is on disk and why, in the layout page's vocabulary.
3. Cut `docs/modules/storage.html` back to the code that reads and writes the format, and give it its risks.
4. Say where a dataset stores the extent of a filtered genome dimension (`docs/topics/continuous-dimensions.html#filtering`).
5. Allow strips of different heights, or reads of part of a block; the intermediate dataset of a reordering needs one of them (`docs/topics/reordering.html#the-intermediate-dataset`).
6. Link the pages from `docs/index.html`.

One disagreement is already an open decision: `docs/topics/continuous-dimensions.html#what-covered-stores`.

Done when the format pages are the only description of what is on disk, and nothing on a page cites the background storage documents for a fact.
