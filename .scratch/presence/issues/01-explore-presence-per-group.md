# Explore whether presence should be per group

Status: closed

## Resolution

Presence is gone from the IR.
Fields are total and `NA` is the only missing (`docs/modules/frames.html#total-fields`).
Sparsity is a layout's fill (`docs/modules/combine.html`), and Hail 2's filtered entries are a Boolean `exists` field kept by the Hail 2 layer (`docs/modules/hail2.html#entry-filtering`).
The text below is the question as it was asked, against the previous design.

## The question

The design records whether an entry is stored once per entry field group, and gives a field a single kind of missingness, `NA`.
Every page assumes this.
It is recorded as an open decision at `docs/modules/combine.html#presence-per-group`, because we are not yet confident in it.

Decide whether to keep it, and if so, close the gaps below.

## What the design says today

Stated in full at `docs/modules/combine.html#presence-fills-and-the-one-rule-for`:

1. An entry exists where any group stores it.
2. A field read from a group that does not store an existing entry is `NA`.
3. A total group stores every entry; unstored coordinates read as the fill.

Strict functions and `NA`-skipping aggregators never look at presence, so they read only the groups they name.
Non-strict functions, entry-counting aggregators (`count`, `collect`) and whole-entry operations (`entries()`, exports, `filter_entries`) need the union of every group's stored coordinates.
The demand pass tracks that need (`Demand.entry_presence`), and a presence group (`Called` for a VDS) supplies the union without reading every group.

## Where it may be weak

These are the places the design leans hardest on the rule.
They are a starting list, not a record of what prompted this issue.

- **The cost of rule 1.** `hl.is_missing(mt.x)` or `hl.agg.count()` on a dataset with no presence group reads every group. We have not measured how often real pipelines hit this, or what it costs.
- **Who maintains the presence group.** Each write and each operation that changes a group's coordinates must keep it equal to the union. The pages do not say which operations do this or what it costs.
- **`Called` is not yet defined.** It is meant to be the VDS presence group, but the `gt_missing_intervals` sidecar it would be built from means "`GT` is missing", which differs wherever a stored call has `LGT = NA` (`docs/topics/run-groups.html#what-called-stores`).
- **Groups become visible to users.** `hl.is_defined(mt.V)` asks whether a group stores the entry. Groups are otherwise a storage detail, and Hail 2 has no such question.
- **Filtering one group.** `filter_entries` removes an entry from every group. Whether a user can drop an entry from one group only, and how they would write it, is not specified.
- **Agreement with Hail 2.** The claim that no Hail 2 operation depends on one field of a stored entry being "not stored" rather than `NA` rests on one example (`variant_qc`'s `n_not_called` and `n_filtered`). It has not been checked against the operations in `docs/background/hail-ir-stress-test.md`.
- **Total groups.** `unfilter_entries` makes groups total with fill `NA`. How that interacts with a sparse or run layout, and whether it must rewrite data, is not worked through.

## Alternatives to weigh

- **Two kinds of missingness on every field**: `NA` and not stored. No presence group, but every field carries a second bitmap and every kernel must handle it.
- **One presence per entry for the whole MatrixTable**, stored once, with every group reading as `NA` where it has no value. Rule 1 becomes a stored fact, not a union, at the cost of always keeping that structure.
- **Keep per-group presence, but require a presence group** on any dataset whose groups differ in coordinates, so the fallback union never runs.

## Done when

- Each Hail 2 operation that can tell `NA` from no entry is listed, with what it reads under each alternative.
- The decision block on `combine` is marked decided, or replaced, with its "would reverse it" line.
- If per-group presence stays: the pages say who maintains the presence group, and `Called` is defined.
