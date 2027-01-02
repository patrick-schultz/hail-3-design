# Write the format pages

Decides: `docs/modules/storage.html#rows-and-entries-in-one-file`

The storage design is still in `docs/background/`: `mt-vds-memory-hierarchy-storage.html` and `columnar-format-evolution-proposal.md`.
Both predate the layout design, and the two have not been reconciled.
No format page exists yet.

To do:

1. List where the storage documents and `docs/topics/layouts.html` disagree: names, levels, placements, sidecars.
2. Write the format pages, one per file under a new `format` directory in the docs: what is on disk and why, in the layout page's vocabulary.
3. Cut `docs/modules/storage.html` back to the code that reads and writes the format, and give it its risks.
4. Say where a dataset stores the extent of a filtered genome dimension (`docs/topics/continuous-dimensions.html#filtering`).
5. Allow strips of different heights, or reads of part of a block; the intermediate dataset of a reordering needs one of them (`docs/topics/reordering.html#the-intermediate-dataset`). Writing after a filter needs the first (`docs/modules/storage.html#small-strips`).
6. Allow column blocks of different widths; concatenating columns leaves short ones (`docs/modules/schedule.html#concatenated`).
7. Say what identifies a version of a stored dataset, since two reads of one version share their dimensions (`docs/topics/why-frames.html#new-dimension-each-call`).
8. Say how a VDS records which part of the genome it covers (`docs/topics/continuous-dimensions.html#joining-genomes`).
9. Say where a VDS stores its strip edges, and the ids of a row's alleles (`docs/topics/combiner.html#strip-edges`, `docs/topics/combiner.html#allele-ids`).
10. Put neighbouring blocks together in one file, so that many small ones are one request; most blocks of an exome VDS are small (`docs/topics/combiner.html#strip-skew`).
11. Say whether two datasets can share block files, so that adding samples writes only new blocks and a new rows frame (`docs/topics/combiner.html#combining-vdss`).
12. Say whether row fields and entries share files.
13. Link the pages from `docs/index.html`.

The prototype has a simpler format, in `docs/modules/storage.html#first-format`.
One disagreement is settled: `gt_missing_intervals` in the storage design becomes the list on `docs/topics/continuous-dimensions.html#what-covered-stores`. The format pages say how it is stored, and whether it also marks low `GQ`.

Done when the format pages are the only description of what is on disk, and nothing on a page cites the background storage documents for a fact.
