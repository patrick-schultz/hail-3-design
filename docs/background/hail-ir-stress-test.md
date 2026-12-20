# Hail 3 IR Stress-Test Guide (Compact Agent Reference)

> **Purpose:** Lightweight (~2k tokens) stress-test rubric for evaluating proposed Hail 3 IRs. For the full user-facing API inventory, see `hail-query-ir-requirements.md`.

---

## 1. Essential Semantic Context

### Datasets & Scopes
- **`Table` (1D):** `(globals, rows, row_key)`. `globals` is a broadcast struct (may hold dicts, arrays, or 2D `NDArray`s) in scope everywhere.
- **`MatrixTable` (2D):** `(globals, cols, col_key, rows, row_key, entries)`. Four scopes: `globals` (`{}`), `rows` (`{row}`), `cols` (`{col}`), `entries` (`{row, col}`). Row/col transforms can aggregate over entries (`agg` across the other axis); entry transforms read all four scopes.
- **`VariantDataset` / VDS (Sparse Genomic 2D):** Paired `reference_data` (per-sample hom-ref intervals `[locus, END]` / `LEN` with `DP`/`GQ`/`MIN_DP`) + `variant_data` (keyed by `(locus, alleles)` with local-allele SVCR fields `LA`, `LGT`, `LAD`, `LPL`) over aligned samples. Semantically defines a value at **every** genomic locus (piecewise-constant continuous locus axis × discrete sample axis).
- **`BlockMatrix` (2D `float64` LA):** Dense or **block-sparse** (omitted blocks = `0.0`) matrix with NumPy broadcasting, transpose, diagonal, slicing, `@`, `sum`, `svd`.

### Core Semantic Invariants
- **Missingness (`NA`):** Every value of every type is nullable. Arithmetic/comparisons propagate `NA`; booleans short-circuit (`False & NA == False`, `True | NA == True`); `filter*` always drops `NA` predicates regardless of `keep`. `NA` sorts last; missing join keys never match, while `group_by`/`distinct`/`agg.group_by` group `NA` keys together.
- **Two-level entry missingness:** IR should be able to express *both* field-level `NA`s inside a present entry struct *and* an absent/filtered entry (`filter_entries`), which omits the cell from `entries()`, `agg.count()`, and downstream `annotate_entries` while **preserving empty rows and empty columns**.
- **Keys, sortedness & uniqueness:** Keys may be empty, non-unique, or composite; IR should explicitly track and exploit **sortedness** and **key-uniqueness** (distinguishing prefix rekeying without shuffle, Cartesian `join`, 1-to-1 `multi_way_zip_join`, and dedup).

### Explicitly Out of Scope (Do Not Require)
- 2D↔1D `localize_entries` / `_unlocalize_entries`, raw `_map_partitions`, and Hail 2 explicit user-facing partitioning controls (`n_partitions`, `repartition`, `naive_coalesce`, manual partition bounds).
- Offline VDS storage-maintenance/compaction tools (`merge_reference_blocks`, `truncate_reference_blocks`) and the Hail 2 performance workaround `filter_intervals(..., split_reference_blocks=False)` (always splitting/clipping in $O(1)$ during sweep is fine).
- `Table.to_matrix_table`, `MatrixTable.from_parts`, simultaneous `agg + scan` inside one map node, Hail 2 internal fanout writers, deprecated `make_table`, Spark interop, `vep`/`nirvana`.
- Dedicated core IR nodes for ops cleanly handled by UDFs/UDAFs (`hl.agg.downsample`, `hl.maximal_independent_set`).

---

## 2. The 16 Stress-Test Cases

For each case, check whether a proposed IR handles it **(a) natively/cleanly**, **(b) with friction/workarounds**, or **(c) hits a hard wall** (and whether it preserves performance—avoiding unnecessary shuffles, $V \times N$ UDF blowups, or densification).

| # | Capability | Required Semantics / Pass Criteria |
|---|---|---|
| **1** | **Continuous / piecewise-constant VDS locus axis** | Express `to_dense_mt`, `interval_coverage`, `filter_intervals` (clipping reference blocks), `segment_reference_blocks`, `vds.split_multi`, `vds.filter_samples(remove_dead_alleles=True)`, `vds.sample_qc`, `impute_sex_chromosome_ploidy`. Must support additive measures (bp, cM, weights) in $O(\text{\# intervals})$, duplicate `(locus, alleles)` keys in `variant_data`, `GT`-only queries skipping `reference_data`, and sampling onto discrete site lists without $O(3\cdot 10^9\text{ bp})$ expansion. |
| **2** | **Entry filtering & empty-axis preservation** | Express `filter_entries` / `unfilter_entries` / `compute_entry_filter_stats` / `concordance`: absent entries are excluded from `agg.count()` and `annotate_entries`, yet rows/cols with 0 surviving entries remain in `R`/`C` (distinct from all-`NA` present entries). |
| **3** | **2D axis grouping → smaller 2D matrix** | Express `group_rows_by(...).aggregate_rows(...).aggregate_entries(...)` and `group_cols_by(...)` (e.g., variant→gene or `interval_coverage` exon×sample), simultaneously reducing axis metadata and 2D entries per `(group, other_axis)` cell. |
| **4** | **Column-axis structural gather / remap** | Express `trio_matrix` (re-indexing cols into `(proband, father, mother)` structs with `NA` when a parent is missing), `choose_cols` (select/reorder/duplicate by index), `collect_cols_by_key`, and `explode_cols` without 1D localization. |
| **5** | **Row explosion & locus-moving rekey** | Express `explode_rows` / `Table.explode` (nested array/set path; empty/`NA` drops row; creates duplicate keys) and `split_multi` / `split_multi_hts` (downcoding `GT`/`PL` via `LA` + `min_rep`) without full-shuffling the ~99% of rows whose locus does not move. |
| **6** | **2D MatrixTable joins & unions** | Express `union_rows`, `union_cols` (`inner`/`outer`, outer misses become absent entries), `full_outer_join_mt` (outer-joining *both* rows & cols, preserving duplicate col keys), and `mt2[mt1.row_key, mt1.col_key]` (`index_entries`). |
| **7** | **Interval joins & genomic range pruning** | Express point-in-interval joins (`ht[mt.locus]` where `ht` is keyed by `tinterval<locus>`, both `all_matches=False` and `all_matches=True` array mode), prefix-key lookups, and storage-level pruning for `filter_intervals`. |
| **8** | **Sortedness, key-uniqueness & hoisting** | Track sortedness and uniqueness across ops (`key_by`, `order_by`, `join`, `multi_way_zip_join`, `distinct`), and hoist `{row}`-only / `{col}`-only UDFs out of $V \times N$ entry evaluation. |
| **9** | **Compositional nested aggregators** | Fuse arbitrarily nested `agg.filter`, `agg.explode`, `agg.group_by` (dynamic-key dict), `agg.array_agg`, and `agg.fold` in a single pass—plus genomic/sketch aggs (`call_stats`, `hardy_weinberg_test`, `inbreeding`, `info_score`, `linreg`, `approx_quantiles`, `take`, `downsample`)—both distributed and over local arrays. |
| **10** | **1D ordered exclusive prefix scans (`hl.scan.*`)** | Support 2-phase distributed exclusive prefix scans over ordered 1D axes (`Table`, `mt.rows`, `mt.cols`): `add_index`, `scan.count`/`sum`/`min`/`max`/`mean`/`take`/`collect`/`filter`/`group_by`/`fold`. *Try to support (not strictly required):* `hl.scan.array_agg` and auto-wrapped statistical/sketch scans. |
| **11** | **Block-sparse `BlockMatrix` algebra** | Express `sparsify_band`, `sparsify_triangle`, `sparsify_row_intervals` (`ld_matrix`, `ld_prune`), `sparsify_rectangles`, elementwise sparsity rules (`+` union, `*` intersection, `+c`/`log` dense), `@`, `tree_matmul`, `svd` without densifying $O(V^2)$ matrices. |
| **12** | **Dense 2D linear algebra & GWAS** | Express `linear_regression_rows` (multi-phenotype), `pca` / `hwe_normalized_pca` (incl. Blanczos/whitened), `grm`, `king`, `pc_relate`, `ibd`, `skat`, and first-class `NDArray` ops (`@`, `qr`, `svd`, `eigh`, `inv`, `solve`) with fused `MT → BLAS` execution and zero-copy `BlockMatrix ↔ MT` round-trips. |
| **13** | **UDFs & iterative per-row solvers** | Express `logistic_regression_rows` (Wald/LRT/Score/Firth), `poisson_regression_rows`, `hl.uniroot`, and user UDFs. **Weigh explicitly:** handle general loops (`hl.experimental.loop`) via UDFs vs. an IR loop construct. |
| **14** | **Deterministic partition-invariant RNG** | Express `hl.rand_*`, `sample_rows`/`cols`, `hl.shuffle`, `balding_nichols_model` with draws invariant to tiling/repartitioning/fusion via pure threaded logical `(row_uid, col_uid)` IDs and per-callsite keys. |
| **15** | **N-way VDS column-block combining & 1D zip join** | Express building `4,096`/`8,192`-sample VDS column-block files from $M$ GVCFs or smaller VDSes (grounded in our sample-major `(strip_id, s, locus)` + self-contained 64-bit `allele_id` storage layout, avoiding global `LA` renumbering) and `Table.multi_way_zip_join` on 1D tables. |
| **16** | **Genomic types & external asset lookups** | Support `tlocus<ReferenceGenome>` (biological contig order, PAR, lengths), `tcall` (variable ploidy/phasing), `lgt_to_gt` / `local_to_global` (`A`/`R`/`G` triangle indexing), `min_rep`, plus FASTA (`sequence_context`) and chain (`liftover`) lookups. |

---

## 3. Canary Pipelines for Quick End-to-End Testing

When evaluating a proposed IR, trace how it represents, optimizes, and lowers these three pipelines:
1. **Chained Multi-Axis QC:** `filter_cols(pop=='EUR') → filter_rows(AF>0.01) → filter_entries(DP>=10) → annotate_entries(z = DP/col.mean_dp) → annotate_rows(qc = agg.group_by(col.cohort, agg.call_stats(GT, alleles))) → filter_rows(qc['A'].AN > 100) → annotate_cols(sqc = agg.stats(DP))` *(tests #2, #8, #9, chaining without self-join/window-sort)*.
2. **Continuous VDS + Linear Algebra:** `vds.filter_intervals(exons, split_reference_blocks=True)` → (a) `interval_coverage(exons)` *(tests #1, #3)* and (b) `GT`-only `to_dense_mt` → `standardized f64` → `bm.T @ bm` + `ld_matrix` (`sparsify_row_intervals`) *(tests #1, #11, #12)*.
3. **Structural 2D Transforms:** `split_multi_hts` → `trio_matrix` → `mendel_errors` + `full_outer_join_mt` (`concordance`) *(tests #2, #4, #5, #6, #16)*.
