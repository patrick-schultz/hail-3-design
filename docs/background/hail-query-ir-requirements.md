# Hail Query User-Facing Functional & IR Requirements Inventory

> **Purpose:** Codebase-grounded inventory of **user-facing** Hail Query functionality, semantics, and edge cases (`Table`, `MatrixTable`, `BlockMatrix`, `VariantDataset` / VDS, `Expression`, `Aggregator`, `Scan`, and `methods/`) that any proposed **Hail 3 IR** must be able to express—either natively or via clean desugaring/UDFs.
>
> **Scope:** Strictly user-facing Python API (`hail/python/hail/`). Hail 2 internal IR primitives and implementation workarounds have been intentionally omitted.

### Explicitly Out of Scope (Deliberately Not Carried Over from Hail 2)
- **2D ↔ 1D localization** (`localize_entries` / `_unlocalize_entries`) — dropped as an API/IR requirement; instead, all user-facing operations that previously relied on it (`trio_matrix`, `full_outer_join_mt`, VDS methods, regressions, PCA) are listed directly below.
- **Raw partition stream transforms** (`_map_partitions`) — dropped; regressions and PCA are captured directly as user-facing requirements.
- **Explicit user-facing partitioning controls** (`n_partitions`, `repartition`, `naive_coalesce`, `_filter_partitions`, `_calculate_new_partitions`, manual reader partition intervals) — partitioning/tiling is owned by the new storage & execution layer.
- **Offline VDS storage maintenance & non-clipping interval filter:** `merge_reference_blocks` and `truncate_reference_blocks` are treated as offline compaction/maintenance tools outside the query IR; `filter_intervals(..., split_reference_blocks=False)` is a Hail 2 performance workaround unnecessary when sample-major clipping is $O(1)$.
- **Dropped constructors & Hail 2 internal/legacy artifacts:** `Table.to_matrix_table`, `MatrixTable.from_parts`; magic axis-count bindings or requiring simultaneous `agg + scan` inside a single map op; internal multi-output fanout writers; deprecated `make_table`; Spark interop (`from_spark`/`to_spark`); `export_elasticsearch`; external CLI wrappers (`vep`/`nirvana`); `ImputeType` as an IR aggregator.

---

## 1. Core Data Models & Axis / Key Semantics

### 1.1 User-Facing Type System
- **Primitives:** `tbool`, `tint32`, `tint64`, `tfloat32`, `tfloat64`, `tstr`.
- **Genomic types:**
  - `tlocus(reference_genome)` — parameterized by a named `ReferenceGenome` carrying contig ordering (biological order, e.g., `chr2 < chr10 < chrX < chrY < chrM`, not lexicographic), contig lengths, `x_contigs`, `y_contigs`, `mt_contigs`, `par` (pseudoautosomal intervals), optional FASTA sequence, and optional liftover chain tables.
  - `tcall` — genotype call supporting variable ploidy (0, 1, 2; haploid/diploid), phasing (`phased: bool`), and arbitrary allele indices.
- **Containers & Composites:** `tarray<T>`, `tset<T>` (unique elements), `tdict<K, V>`, `tstruct{f1: T1, ...}` (ordered named fields, arbitrary names via backtick escaping), `ttuple(T0, T1, ...)`, `tinterval<P>` (`start`, `end`, `includes_start`, `includes_end`), `tndarray<E, ndim>` (fixed rank `ndim`, dynamic shape, first-class value storable in globals and rows).
- **Dataset Types:**
  - `Table`: `(globals: tstruct, rows: tstruct, row_key: list[str])`
  - `MatrixTable`: `(globals: tstruct, cols: tstruct, col_key: list[str], rows: tstruct, row_key: list[str], entries: tstruct)`
  - `VariantDataset` (VDS): paired sparse `reference_data` + `variant_data` over aligned samples and genomic loci (semantically a continuous/piecewise-constant genomic axis × discrete sample axis).
  - `BlockMatrix`: 2D (or 0D/1D) `float64` matrix with optional block-level sparsity (implicit `0.0` outside active blocks).

### 1.2 Globals (Broadcast Metadata)
- Both `Table` and `MatrixTable` carry a `globals` struct that is in scope inside every row, column, entry, filter, and aggregation expression.
- Globals can hold large structured values (dicts, arrays, 2D `NDArray`s such as QR factors or PCA loadings, VDS metadata like `ref_block_max_length`).
- Cross-dataset global referencing: `t.index_globals()` and `mt.index_globals()` embed one dataset's globals lazily inside another dataset's expressions without collecting to Python.

### 1.3 Sortedness, Keys & Uniqueness
*(Note: Hail 2's UI has historical quirks—e.g., `key_cols_by` does not sort columns until `.cols()`/`.entries()` is called, and `union_cols` silently deduplicates rows while `Table.join` takes a Cartesian product. Any new IR should cleanly represent and exploit **sortedness** and **key-uniqueness** so user-facing policies can be decided cleanly.)*
- **Keyed vs. unkeyed:** Tables and MatrixTable rows/cols can be keyed (by 1+ fields) or unkeyed (`key=[]`).
- **Sortedness:** Keyed Tables and MatrixTable rows are ordered ascending lexicographically by key; shortening a key to a prefix or asserting pre-sorted order avoids sorting. `order_by` sorts by arbitrary expressions (ascending/descending) and unkeys.
- **Duplicate keys:** Permitted on Tables and MatrixTable rows/cols; operations must distinguish Cartesian-product joins (`Table.join`), arbitrary-one-match lookups (`index(..., all_matches=False)`), all-matches collection (`index(..., all_matches=True)`), deduplication (`distinct`), and 1-to-1 zip joins (`multi_way_zip_join`).
- **Key field protection:** Key fields cannot be dropped or mutated in place without rekeying.

### 1.4 Missingness (`NA`) Semantics
- **Universal nullability:** Every value of every Hail type (primitives, structs, array elements, keys, entire entry structs) can be `NA`.
- **Propagation & three-valued logic:** Arithmetic/comparisons/field access/indexing propagate `NA`; booleans short-circuit (`False & NA == False`, `True | NA == True`); `hl.if_else(NA, a, b)` → `NA`; `hl.coalesce` skips `NA`; `hl.is_defined` / `hl.is_missing` return non-missing `bool`.
- **Filters:** `NA` predicate always drops the record regardless of `keep=True` or `keep=False`.
- **Sorting & joins:** `NA` sorts last; missing join keys never match in joins, while `group_by` / `distinct` / `agg.group_by` group `NA` keys together.
- **Two-level entry missingness (`filter_entries`):** An IR should be able to express **both** field-level `NA`s inside a present entry struct **and** an absent/filtered entry struct (which preserves empty rows/cols while excluding absent cells from `entries()`, `agg.count()`, and downstream `annotate_entries`).

---

## 2. Table (1D) Operations (`table.py`)

### 2.1 Sources & Imports
- **Native & tabular formats:** `read_table`, `import_table` / `import_csv` (with optional type inference, regex filter/find-replace, comments, quoting, custom missing strings, source-file column, BGZ/GZ), `import_lines`, `import_avro`.
- **Genomic formats:** `import_bed`, `import_locus_intervals`, `import_fam`, `hl.experimental.import_gtf`.
- **Synthetic & interop:** `hl.utils.range_table(n)`, `hl.utils.genomic_range_table(n)`, `Table.parallelize(rows, schema, key, globals)`, `Table.from_pandas`.
- **Projections from 2D/LA:** `mt.rows()`, `mt.cols()`, `mt.entries()`, `mt.globals_table()`, `bm.entries()`, `bm.to_table_row_major()`.

### 2.2 Transforms, Filtering & Ordering
- **Globals & rows:** `annotate_globals`, `select_globals`, `transmute_globals`, `annotate`, `select`, `transmute`, `drop`, `rename` (atomic, updates keys), `flatten` (unnests structs into dotted names), `expand_types` (expands genomic/complex types to structs/arrays).
- **Indexing & slicing:** `add_index` (0-based sequential row index), `head(n)`, `tail(n)`, `take(n)`, `sample(p, seed)`.
- **Filtering:** `filter(expr, keep=True)`, `hl.filter_intervals(ht, intervals, keep=True)` (supports key prefix or first key field; prunes non-overlapping data when `keep=True`), `distinct()`.
- **Keys & ordering:** `key_by(*keys, **named_keys)`, `order_by(*exprs)` (supports `hl.asc`/`hl.desc`, unkeys).

### 2.3 Joins, Indexing & Unions
- **`ht.join(right, how='inner'|'left'|'right'|'outer')`:** Positional key-type join (supports prefix join key), Cartesian product on duplicate keys, `NA` keys never match, merges globals.
- **`ht.index(*exprs, all_matches=False)` / `ht[exprs]`:**
  - Exact key or prefix key lookup (1 match or `array` of all matches).
  - Arbitrary foreign-key lookup (not aligned with left table's key).
  - **Interval join:** `right` keyed by `tinterval<P>`, indexed by expression of type `P` (returns arbitrary overlapping interval when `all_matches=False`, or `array` of all overlapping intervals when `all_matches=True`).
- **`semi_join(other)` / `anti_join(other)`:** Filter by key/prefix/interval membership.
- **`Table.multi_way_zip_join(tables, data_field_name, global_field_name)`:** N-way outer zip join over identically-typed keyed tables producing `{*key, data: array<value>}` (1-to-1 per key, no Cartesian product).
- **`union(*tables, unify=False)`:** Multiset union preserving key (`unify=True` promotes/pads missing fields with `NA`).

### 2.4 Grouping, Aggregation, Scans & Explode
- **`group_by(*keys, **named_keys).aggregate(**exprs)`:** Arbitrary key grouping with arbitrary `hl.agg.*` expressions.
- **`collect_by_key(name='values')`:** Groups rows sharing the existing key into `array<value_struct>`.
- **`aggregate(expr)` / `all(expr)` / `any(expr)`:** Full-table scalar reduction (with optional lazy expression mode `_localize=False`).
- **`hl.scan.*` inside `annotate`/`select`/`transmute`:** Exclusive prefix scans over ordered rows (see §6.2).
- **`explode(field, name=None)`:** Explodes an `array` or `set` at an arbitrary nested struct path, duplicating the row per element (empty/`NA` drops row; preserves key, creating duplicates).

### 2.5 Conversions, Actions & Outputs
- **Table → MatrixTable:** `to_matrix_table_row_major(columns, ...)` (wide table → MT). *(Note: coordinate pivot `to_matrix_table` is out of scope.)*
- **Actions:** `count()`, `collect()`, `show()`, `describe()`, `summarize()`, `to_pandas()`, `checkpoint()`, `persist()`/`cache()`.
- **Writes:** `write` (native), `export` (TSV/CSV with header/types/parallel options).

---

## 3. MatrixTable (2D) Operations (`matrixtable.py`)

### 3.1 Sources & Imports
- `read_matrix_table`, `hl.utils.range_matrix_table`, `import_vcf`, `import_bgen` (with `included_variants` index pushdown), `import_plink`, `import_gen`, `import_matrix_table` (TSV), `MatrixTable.from_rows_table(ht)` (0-column MT), `hl.balding_nichols_model` (synthetic genotype simulation).

### 3.2 Axis & Entry Transforms
- Four scopes: `globals` (`{}`), `rows` (`{row}`), `cols` (`{col}`), `entries` (`{row, col}`).
- `annotate_*`, `select_*`, `transmute_*` on globals, rows, cols, and entries; multi-scope `drop(*exprs)` and atomic `rename(fields)`.
- `annotate_rows` / `select_rows` / `transmute_rows` support `hl.agg.*` over entries (reducing across cols) and `hl.scan.*` along rows.
- `annotate_cols` / `select_cols` / `transmute_cols` support `hl.agg.*` over entries (reducing across rows) and `hl.scan.*` along cols.
- `annotate_entries` / `select_entries` / `transmute_entries` have read access to globals, row fields, col fields, and entry fields (no agg/scan).

### 3.3 Filtering & Entry Sparsity
- **`filter_rows(expr, keep=True)`:** Predicate may include `hl.agg.*` over entries (e.g., `hl.agg.mean(mt.GQ) > 20`).
- **`filter_cols(expr, keep=True)`:** Predicate may include `hl.agg.*` over entries.
- **`filter_entries(expr, keep=True)`:** Marks failing (or `NA`) entries as filtered/absent while **preserving all rows and columns (including empty ones)**.
- **`unfilter_entries()`:** Materializes every filtered/absent entry as a present struct with all fields set to `NA`.
- **`compute_entry_filter_stats(row_field, col_field)`:** Annotates rows and cols with `n_filtered`, `n_remaining`, and `fraction_filtered`.
- **`hl.filter_intervals(mt, intervals, keep=True)`:** Row-axis genomic interval filter.

### 3.4 Grouping & Cross-Axis Reductions
- **`group_rows_by(*exprs, **named_exprs)` (`GroupedMatrixTable`):** Reduces rows into a **smaller 2D MatrixTable**, simultaneously supporting `.aggregate_rows(...)` (row metadata per group) and `.aggregate_entries(...)` (entry agg per `(row_group, col)` cell).
- **`group_cols_by(*exprs, **named_exprs)` (`GroupedMatrixTable`):** Reduces columns into a **smaller 2D MatrixTable**, simultaneously supporting `.aggregate_cols(...)` and `.aggregate_entries(...)` per `(row, col_group)` cell.
- **Full reductions:** `aggregate_rows(expr)`, `aggregate_cols(expr)`, `aggregate_entries(expr)`.
- **Axis slicing & indexing:** `rows()`, `cols()`, `entries()`, `globals_table()`, `head(n_rows, n_cols)`, `tail(n_rows, n_cols)`, `sample_rows(p, seed)`, `sample_cols(p, seed)`, `add_row_index()`, `add_col_index()`.

### 3.5 Structural Remapping, Joins & Unions
- **Column remapping:**
  - `choose_cols(indices: list[int])`: select, reorder, or duplicate columns by integer position.
  - `collect_cols_by_key()`: groups duplicate column keys so every non-key col field and entry field becomes an aligned `array`.
  - `distinct_by_col()` and `distinct_by_row()`.
- **Axis explosion:** `explode_rows(field)` and `explode_cols(field)` (explodes `array`/`set` at any nested struct path, duplicating entries along the exploded axis; drops empty/`NA` elements; preserves keys).
- **Keying:** `key_rows_by`, `key_cols_by`.
- **Table → MT indexing:**
  - `ht[mt.row_key]` / `mt.index_rows(*exprs, all_matches=...)`: exact, prefix, foreign-key, or **interval join** onto rows.
  - `ht[mt.col_key]` / `mt.index_cols(*exprs, all_matches=...)`: exact or foreign-key join onto cols.
- **2D MT ↔ MT joins & unions:**
  - `union_rows(*datasets)`: concatenates rows of MTs with matching column keys/order (multiset union).
  - `union_cols(other, row_join_type='inner'|'outer', drop_right_row_fields=True)`: concatenates columns while inner- or outer-joining rows (outer join creates absent/filtered entries where a row is missing on one side).
  - `hl.experimental.full_outer_join_mt(left, right)`: full outer join on **both** rows and columns (preserving duplicate column keys via Cartesian product).
  - `mt2.index_entries(row_exprs, col_exprs)` / `mt2[mt1.row_key, mt1.col_key]`: joins entry values from one MT onto another MT (or Table) by `(row, col)` keys.

### 3.6 Outputs
- `write` (native), `export_vcf` (with `tabix`, `parallel`, `metadata`), `export_gen`, `export_bgen`, `export_plink`, `BlockMatrix.from_entry_expr` / `write_from_entry_expr`.

---

## 4. VDS (Sparse `VariantDataset`) Operations (`vds/`, `vds/combiner/`)

### 4.1 Model & User-Facing Semantics
- Pairs sparse **reference blocks** (`reference_data`: per-sample hom-ref intervals `[locus, END]` / `LEN` carrying `DP`/`GQ`/`MIN_DP` etc., optional `ref_block_max_length`) with sparse **variant calls** (`variant_data`: keyed by `(locus, alleles)`, using local-allele SVCR encoding `LA`, `LGT`, `LAD`, `LPL`, `LPGT`, `RGQ`, `gvcf_info`, `gvcf_filters`) over aligned samples.
- Semantically defines a value at **every genomic locus** for every sample (continuous/piecewise-constant locus axis × discrete sample axis).

### 4.2 I/O & GVCF / VDS Combiner
- `hl.vds.read_vds(path, intervals=...)`, `vds.write(path)`, `vds.validate(check_data=...)`, `vds.n_samples()`, `vds.checkpoint()`.
- `hl.vds.read_dense_mt(path)` — direct streaming densification from a VDS on disk.
- `hl.vds.import_vcf` / `hl.vds.export_vcf` / `VariantDataset.from_merged_representation(mt)` — SVCR-VCF import/export (`LEN`, `LAA`/`LA`, `LGT`/`GT`).
- **Combiner (`hl.vds.new_combiner`, `combine_variant_datasets`, `combine_r_vds`):** Multi-way assembly of GVCFs and/or smaller VDSes into target `4,096`/`8,192`-sample column-block files (under Hail 3's sample-major `(strip_id, s, locus)` + self-contained 64-bit `allele_id` storage layout, this is strip-aligned column concatenation plus 1D `variant_rows` union-distinct, avoiding Hail 2's row-major global `LA` renumbering).

### 4.3 Core VDS Transformations & Analytics
- **`to_dense_mt(vds)`:** Densifies reference blocks onto variant loci (producing a standard dense `MatrixTable`).
- **`to_merged_sparse_mt(vds)`:** Merges `reference_data` and `variant_data` into a single sparse `MatrixTable`.
- **`filter_samples(vds, samples, keep, remove_dead_alleles=False)`:** Filters samples across both components, drops empty rows, and optionally compacts `alleles` and renumbers `LA` to drop alleles with zero remaining carriers.
- **`filter_variants(vds, variants_table, keep)`:** Filters `variant_data` by variant table while preserving `reference_data`.
- **`filter_intervals(vds, intervals, keep=True)`** & **`filter_chromosomes(...)`:** Filters genomic intervals, clipping reference blocks cleanly to interval boundaries.
- **`segment_reference_blocks(ref, intervals)`:** Splits/clips reference blocks exactly at target interval boundaries. *(Offline storage-maintenance tools `truncate_reference_blocks` and `merge_reference_blocks` live outside the query IR.)*
- **`split_multi(vds, filter_changed_loci=False)`:** Splits multiallelic rows in `variant_data` into biallelic rows via `min_rep`, downcoding `LGT`/`LPGT`/`LAD`/`LPL`/`GQ` via `LA` and dropping `LA`.
- **`interval_coverage(vds, intervals, gq_thresholds, dp_thresholds)`:** Integrates per-sample base-pair coverage and DP/GQ threshold statistics over each interval, returning an **interval × sample `MatrixTable`**.
- **`impute_sex_chromosome_ploidy(vds, calling_intervals, ...)`:** Computes per-contig coverage over PAR-segmented calling intervals to infer chrX/chrY ploidy per sample.
- **`hl.vds.sample_qc(vds)`:** Combines variant-level QC (SNP/indel/het/TiTv via `lgt_to_gt`) with reference-block base-pair coverage/DP/GQ integrals.
- **`hl.vds.lgt_to_gt(lgt, la)`** & **`hl.vds.local_to_global(array, la, n_alleles, fill_value, number='A'|'R'|'G')`:** Local-to-global allele remapping functions (including VCF `Number=G` genotype triangle indexing).
- **`VariantDataset.union_rows(*vdses)`:** Row-wise union of disjoint VDSes.

---

## 5. BlockMatrix (Linear Algebra) Operations (`linalg/blockmatrix.py`)

### 5.1 Creation, Sparsification & I/O
- **Creation:** `BlockMatrix.read`, `fromfile`, `from_numpy`, `from_ndarray`, `fill`, `random(n_rows, n_cols, seed, gaussian)`, `from_entry_expr` / `write_from_entry_expr` (with optional row/col `mean_impute`, `center`, `normalize`; note missing values fail unless `mean_impute=True`, whereas IEEE `NaN` is distinct from missing).
- **Sparsification & Densification (implicit `0.0` outside active blocks):**
  - `sparsify_band(lower, upper, blocks_only=False)` (`lower <= j - i <= upper`)
  - `sparsify_triangle(lower=False, blocks_only=False)`
  - `sparsify_row_intervals(starts, stops, blocks_only=False)` (per-row `[starts[i], stops[i])` windows — essential for `ld_matrix` & `ld_prune`!)
  - `sparsify_rectangles(rectangles)` (union of `[r0, r1, c0, c1]` boxes)
  - `densify()`
- **Outputs:** `write`, `tofile`, `to_numpy`, `to_ndarray`, `entries(keyed=True)` (emits active blocks only when sparse), `to_table_row_major`, `to_matrix_table_row_major`, `export` (full/lower/upper triangle), `export_rectangles`, `rectangles_to_numpy`.

### 5.2 Arithmetic, Matrix Algebra & Slicing
- **Elementwise & NumPy broadcasting:** `+`, `-`, `*`, `/`, `**`, unary `-`, `abs`, `sqrt`, `log`, `ceil`, `floor` across scalars, row vectors `[1, N]`, col vectors `[M, 1]`, and matrices `[M, N]`, preserving block-sparsity whenever mathematically valid (union for `+/-`, intersection for `*`, dense for non-zero-preserving ops like `+ c`, `log`, `/`).
- **Structural & indexing:** `T` (transpose), `diagonal()`, `filter_rows`, `filter_cols`, `filter`, scalar indexing `bm[i, j]`, slicing `bm[r_slice, c_slice]` (with step > 1 and negative indices).
- **Contractions & reductions:** `@` (matrix multiplication, skipping zero blocks when sparse), `tree_matmul` (scalable inner-dimension split matmul), `sum(axis=None|0|1)`, `svd(compute_uv, complexity_bound)`.

---

## 6. Expressions, Aggregators, Scans, RNG & Flagship Methods

### 6.1 Compositional Aggregators (`hl.agg.*`)
- **Freely nestable combinators** (runnable both in distributed reductions and on local arrays):
  - `agg.filter(cond, agg_expr)` — predicated sub-aggregation (multiple differently-filtered aggs fuse into one pass).
  - `agg.explode(f, collection)` — explodes an array/set per record into an inner aggregator.
  - `agg.group_by(key_expr, agg_expr)` → `tdict<K, V>` — dynamic-key stratified aggregation in a single pass (freely nestable, e.g., `group_by` inside `group_by`).
  - `agg.array_agg(f, array)` → `tarray<R>` — independent aggregator per index of equal-length arrays.
  - `agg.fold(zero, seq_op, comb_op)` — arbitrary user-defined monoid/semigroup fold.
- **Primitive & derived aggregators:**
  - *Numeric/boolean:* `count`, `count_where`, `sum`, `array_sum`, `ndarray_sum`, `product`, `min`, `max`, `any`, `all`, `mean`, `stats` (mean/stdev/min/max/sum/count), `fraction`, `corr`, `hist`.
  - *Collections, Top-K & Sketches:* `collect`, `collect_as_set`, `counter`, `take(n, ordering=...)` (top-K with arbitrary sort key), `approx_cdf(k)` / `approx_quantiles` / `approx_median`, `downsample` (2D scatter-plot binning; standard UDAF), `_reservoir_sample`.
  - *Genomics / statistical:* `call_stats(call, alleles)`, `hardy_weinberg_test(call)`, `inbreeding(call, prior)`, `info_score(gp)`, `linreg(y, x, nested_dim, weight)`.

### 6.2 Ordered Running Prefix Scans (`hl.scan.*`)
- **Required (core 1D ordered exclusive prefix scans):** Running scans along ordered 1D axes (`Table` rows, `MatrixTable` rows, `MatrixTable` cols) such as `add_index` / `add_row_index` / `add_col_index`, `hl.scan.count`, `hl.scan.sum`, `min`/`max`, `mean`/`stats`/`fraction`/`any`/`all`/`product`, `take`/`collect`/`counter`, `filter`, `group_by`, and `fold`.
- **Try to support, not strictly required:** `hl.scan.array_agg` (user-facing per-index array prefix scan on 1D axes) and the heavier statistical/sketch scans auto-exposed from `hl.agg.*` (`scan.linreg`, `scan.hardy_weinberg_test`, `scan.inbreeding`, `scan.info_score`, `scan.call_stats`, `scan.approx_cdf`/`approx_quantiles`). If 1D prefix scans are implemented generically over monoid `AggregateUDF`s, most of these come nearly for free—just without letting them complicate the 2D IR (and without needing Hail 2's internal 2D scans like `_densify` or localized-entry `array_agg(scan.fold)`).

### 6.3 Genomic Expressions, `NDArray` Linear Algebra, Loops/UDFs & RNG
- **Genomic primitives:** `Locus` methods (`global_position`, `in_autosome`, `in_autosome_or_par`, `in_x_par`/`nonpar`, `in_y_par`/`nonpar`, `in_mito`, `window(before, after)`), external-asset ops (`sequence_context`/`get_sequence` via FASTA, `hl.liftover` via chain files), variant normalization (`hl.min_rep`, `is_snp`, `is_indel`, `is_transition`, `is_star`), `Call` ops (`unphase`, `downcode`, `n_alt_alleles`, `one_hot_alleles`, `unphased_diploid_gt_index`, `gq_from_pl`, `pl_to_gp`, `pl_dosage`, `gp_dosage`, `mendel_error_code`).
- **In-expression `NDArray` linear algebra (`hl.nd.*`):** creation, reshaping, slicing, broadcasting, elementwise maps, reductions, `@` matmul, `qr`, `svd`, `eigh`, `inv`, `solve`, `solve_triangular`.
- **Statistical & math functions:** `pnorm`/`qnorm`, `pchisqtail`/`qchisqtail`, `pgenchisq` (Davies method for SKAT), `pgamma`/`qgamma`, `pT`, `pF`, `phyper`, `ppois`/`qpois`, `binom_test`, `fisher_exact_test`, `chi_squared_test`, `contingency_table_test`, `cochran_mantel_haenszel_test`, `hardy_weinberg_test`, `uniroot`, `entropy`, `hamming`, `json`/`parse_json`, `strftime`/`strptime`, `binary_search`, `segment_intervals`, `hl.case()...or_error(...)`.
- **General loops vs. UDFs (`hl.experimental.loop` — weigh carefully):** Hail exposes `hl.experimental.loop` (tail-recursive loops inside expressions), primarily used for iterative numerical solvers (IRLS in `logistic_regression_rows`, `poisson_regression_rows`, Firth regression, and `hl.uniroot`). **Design question to weigh:** in Hail 3, should general loops be supported in the IR, or handled via **UDFs** (which we will want to support anyway)?
- **Deterministic, partition-invariant RNG:** `hl.rand_bool`, `rand_unif`, `rand_norm`, `rand_norm2d`, `rand_pois`, `rand_int32`/`64`, `rand_beta`, `rand_gamma`, `rand_cat`, `rand_dirichlet`, `rand_hyper`, `rand_multi_hyper`, `hl.shuffle`, `sample_rows`/`sample_cols`, `balding_nichols_model`. Draws must be deterministic and independent of physical partitioning/fusion (achievable by threading stable logical IDs through datasets).

### 6.4 Flagship User-Facing Statistical & Genomic Methods (`methods/`)
Any proposed Hail 3 IR + UDF/library layer must cleanly express all of these without needing Hail 2's localization or partition-stream hacks:
- **GWAS & regression:** `linear_regression_rows` (including multi-phenotype & pass-through fields), `logistic_regression_rows` (Wald, LRT, Score, Firth), `poisson_regression_rows`, `skat` (linear & logistic gene-burden tests), `linear_mixed_regression_rows` / GRM-based workflows.
- **Population structure & relatedness:** `pca`, `hwe_normalized_pca` (including whitened/randomized Blanczos PCA), `genetic_relatedness_matrix`, `realized_relationship_matrix`, `king`, `pc_relate`, `identity_by_descent`.
- **LD, graphs & windowing:** `row_correlation`, `ld_matrix` (locus-windowed block-sparse correlation), `ld_prune`, `hl.maximal_independent_set` (local graph greedy MIS with optional `tie_breaker` — clean library/UDF op rather than a core IR primitive), `hl.linalg.utils.locus_windows`.
- **Variant & family genetics:** `split_multi`, `split_multi_hts` (locus-preserving fast path + locus-moving sort merge), `trio_matrix` (re-indexing columns into `(proband, father, mother)` trios with `NA` for missing parents), `mendel_errors`, `de_novo`, `transmission_disequilibrium_test`, `concordance` (2D outer join distinguishing absent entry vs. missing `GT`), `sample_qc`, `variant_qc`, `impute_sex`.

---

## 7. Stress-Test Checklist (Core Capabilities Any Proposed IR Must Handle)

| # | Stress-Test Capability | Representative User-Facing Operations | What It Stress-Tests in a Proposed IR |
|---|---|---|---|
| **1** | **Continuous / piecewise-constant locus axis & intervals** | `vds.to_dense_mt`, `vds.interval_coverage`, `vds.filter_intervals`, `vds.segment_reference_blocks`, `vds.split_multi`, `vds.filter_samples(remove_dead_alleles=True)`, `vds.sample_qc`, `impute_sex_chromosome_ploidy` | Measure-weighted integrals over intervals (bp, cM, weights), duplicate `(locus, alleles)` keys in `variant_data`, continuous→discrete sampling (`densify`), interval splitting, and skipping `reference_data` on `GT`-only queries. |
| **2** | **Entry filtering & two-level missingness** | `mt.filter_entries`, `mt.unfilter_entries`, `compute_entry_filter_stats`, `concordance`, `sample_qc`, `variant_qc` | Expressing both absent/filtered entries (preserving empty rows/cols) and present all-`NA` entry structs without losing 2D domain invariants. |
| **3** | **2D axis grouping into smaller 2D matrices** | `mt.group_rows_by(...).aggregate(...)`, `mt.group_cols_by(...).aggregate(...)`, `vds.interval_coverage` | Simultaneously aggregating axis metadata AND 2D entries per `(group, other_axis)` cell into a new 2D matrix. |
| **4** | **Column-axis structural gather / remapping** | `trio_matrix`, `choose_cols`, `collect_cols_by_key`, `explode_cols` | Gathering/reordering/duplicating columns by index (including `NA` parent indices in `trio_matrix`) without falling back to 1D localization. |
| **5** | **Row explosion & locus-moving rekey** | `split_multi`, `split_multi_hts`, `explode_rows`, `Table.explode` | Exploding nested array/set paths, handling duplicate keys, and avoiding full shuffles for the ~99% of variants whose locus does not move under `min_rep`. |
| **6** | **2D MatrixTable joins & unions** | `union_rows`, `union_cols` (`inner`/`outer`), `full_outer_join_mt`, `index_entries` | Aligning/joining two 2D matrices along one or both axes (producing absent entries on outer misses and handling duplicate keys cleanly). |
| **7** | **Interval joins & genomic range pruning** | `ht[mt.locus]` (interval-keyed table, `all_matches=True/False`), `hl.filter_intervals`, `vds.filter_intervals` | Point-in-interval joins (1-match and all-matches array), prefix-key lookups, and storage-level range pruning. |
| **8** | **Sortedness & key-uniqueness contracts** | `key_by`, `key_rows_by`, `key_cols_by`, `order_by`, `distinct`, `join`, `multi_way_zip_join` | Tracking and exploiting sort order and key uniqueness cleanly (distinguishing Cartesian joins, 1-to-1 zip joins, and prefix rekeying without shuffles). |
| **9** | **Compositional nested aggregators** | `agg.group_by`, `agg.array_agg`, `agg.explode`, `agg.filter`, `agg.fold` + genomic/sketch aggs (`call_stats`, `approx_quantiles`, `take`, `linreg`, `inbreeding`, `info_score`) | Single-pass fusion of arbitrarily nested dynamic-keyed, per-element, exploded, and predicated aggregators (both distributed and over local arrays). |
| **10** | **1D ordered prefix scans** | `add_index`, `add_row_index`, `add_col_index`, `hl.scan.sum`/`count`/`take`/`group_by`/`fold` | Two-phase distributed exclusive prefix scans over ordered 1D axes (`Table`, `mt.rows`, `mt.cols`), while deciding which `hl.scan.*` ops to support. |
| **11** | **Block-sparse `BlockMatrix` algebra & sparsifiers** | `ld_matrix`, `ld_prune`, `bm.svd`, `sparsify_band`, `sparsify_triangle`, `sparsify_row_intervals`, `sparsify_rectangles`, `bm.T @ bm`, `tree_matmul` | Preserving block-level zero sparsity through matrix multiplication and elementwise ops so $O(V^2)$ windowed matrices never densify. |
| **12** | **Dense 2D linear algebra & multi-phenotype GWAS** | `linear_regression_rows`, `logistic_regression_rows`, `poisson_regression_rows`, `skat`, `pca`, `hwe_normalized_pca`, `pc_relate`, `king`, `identity_by_descent`, `hl.nd.*` | Fusing MT entry expressions directly into blocked BLAS/LAPACK (`dgemm`, `qr`, `svd`, `eigh`, `solve`) and per-row/per-gene `NDArray` math without `TableMapPartitions` or localization. |
| **13** | **UDFs & iterative per-row solvers (`hl.experimental.loop`)** | `logistic_regression_rows` (IRLS / Firth), `poisson_regression_rows`, `hl.uniroot`, `hl.experimental.loop`, user UDFs | Supporting user/library UDFs cleanly and weighing whether general loops belong solely in UDFs or also in the IR. |
| **14** | **Deterministic partition-invariant RNG** | `hl.rand_*`, `sample_rows`/`sample_cols`, `hl.shuffle`, `balding_nichols_model` | Threading stable logical row/col IDs so random draws are invariant to physical tiling, repartitioning, and fusion. |
| **15** | **N-way VDS column-block combining & 1D zip join** | `hl.vds.new_combiner`, `combine_variant_datasets`, `Table.multi_way_zip_join` | Efficiently packing $M$ GVCFs / smaller VDSes into target `4,096`/`8,192`-sample column-block files (strip-aligned concat + 1D allele union under 64-bit `allele_id`), plus 1D `multi_way_zip_join`. |
| **16** | **Genomic types & external asset lookups** | `tlocus<ReferenceGenome>`, `tcall`, `hl.min_rep`, `hl.liftover`, `locus.sequence_context`, `lgt_to_gt`, `local_to_global` (`A`/`R`/`G`) | Contig ordering, PAR metadata, VCF allele-triangle indexing, and FASTA/liftover chain asset lookups inside expressions. |
