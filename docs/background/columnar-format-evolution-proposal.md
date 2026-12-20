# Evolving Hail's Columnar Format (#15949): Lessons from Iceberg and Delta Lake

**Status:** Discussion Draft  
**Context:** Next-generation table & matrix table format for Hail 2 → Hail 3 (building on the draft spec in PR #15949, `dev-docs/hail-query/columnar-format-spec.md`, v0.1).

---

## 1. Executive Summary

PR #15949 proposes a minimalist columnar format (`hail-columnar`) using a `manifest.json` root, Parquet file tables, UUID-named immutable Parquet data files, `PARQUET:field_id`, and Arrow extension types for genomics primitives. In effect, #15949 is already a **single-snapshot, single-level table format**.

This document evaluates whether Hail should instead adopt an open lakehouse table format (**Apache Iceberg** or **Delta Lake**), and argues for a **hybrid approach**:

1. **Keep and evolve Hail's own lightweight table format (starting from #15949)** as Hail's primary native storage format—tailored for catalog-less object storage, low-frequency batch updates, strict range partitioning, multi-component `MatrixTable`s, Arrow extension types, and future container neutrality (e.g., Vortex in Hail 3).
2. **Cherry-pick high-leverage primitives from Iceberg, Delta Lake, and modern columnar stores** as incremental upgrades to #15949—most importantly atomic conditional-PUT commits, true `field_id`-based schema evolution, sharded file tables for structural sharing, and row-aligned **Field Groups** for zero-rewrite field additions.
3. **Support zero-copy metadata-only export to Iceberg and Delta Lake** (plus thin Arrow-native readers for DataFusion, DuckDB, and Polars) so external SQL/BI engines can query published Hail datasets without duplicating terabytes of Parquet files.

---

## 2. Why Evolve #15949 Instead of Adopting Iceberg or Delta Lake Natively?

### Hail's Target Workload Profile
* **No external catalog service:** A dataset must be self-contained at a path (`gs://...`, `s3://...`, POSIX). Requiring a REST Catalog, Glue, Hive Metastore, or Unity Catalog is a non-starter.
* **Low update frequency:** Batch/biobank cadence (periodic releases, adding cohorts, adding new variant annotations, re-running QC), not high-QPS streaming OLTP.
* **Additions dominate deletions:** Adding rows, adding `MatrixTable` sample blocks, and **adding populated annotation fields** are far more common than row deletions.
* **Sorted key-range partitioning:** Certified intra-file sort order + tight per-file bounds on composite keys (`(locus, alleles)`) enable shuffle-free merge joins and $O(\log P)$ interval pruning; keeping partitions strictly disjoint (or bounded-overlap across a small number of sorted runs) avoids read amplification and preserves simple 1D `MatrixTable` partition indexing.
* **Multi-component datasets:** A dense `MatrixTable` atomically couples four components (`globals`, `rows`, `cols`, `entries`) with aligned row groups and 2D column blocks, and future dataset kinds (such as VDS) will couple their own multi-component tables under the same atomic manifest.

### Structural Friction with Iceberg and Delta Lake

| Requirement | Apache Iceberg | Delta Lake | Hail `#15949` + Proposed Extensions |
|---|---|---|---|
| **Catalog-less object storage** | Poor. Ecosystem assumes a catalog; `HadoopCatalog` is unsafe on S3/GCS and deprecated. | Good historically (`_delta_log/` + conditional PUT), though increasingly moving toward Catalog-Managed Commits to avoid `LIST` and enable multi-table transactions. | **Native.** Single `GET` on `manifest.json` + storage conditional `PUT`. Zero `LIST` calls, zero external services. |
| **Sorted key-range partitioning & shuffle-free merge joins** | Partial. `sort_order_id` + `[min, max]` bounds *can* support shuffle-free $k$-way merge joins on a primitive key like `locus: int64` (with compaction to bound overlap $k$), **but** `sort-order` and manifest bounds only support primitives—not composite keys with `list`/`array` fields like `(locus, alleles)`—and hidden partitioning uses fixed-width transforms rather than data-adaptive quantiles. | Poor. No protocol-level `sort_order` certifying intra-file sort order; Liquid Clustering / Z-Order deliberately sacrifice 1D order for multi-dimensional locality. | **First-class invariant:** certified composite-key sort order + typed `start`/`end` key structs. Strict disjointness gives the zero-merge ($k=1$) fast path, and can be relaxed to bounded-overlap sorted runs (LSM style) if cheap interleaved appends are needed. |
| **Multi-component (`MatrixTable` / VDS) atomicity** | No multi-table atomic commits without a catalog; no 2D column-block or aligned-row-group model. Requires a Hail wrapper manifest anyway. | Same—object-store conditional `PUT` cannot atomically commit across separate `rows`/`cols`/`entries` tables without a catalog. | **Single atomic `manifest.json`** commits all components together, with an extensible `kind` for future multi-component layouts (e.g., VDS). |
| **Genomics types (`locus`, `call`, `set`, `ndarray`, reference genomes)** | Closed SQL type system; no Arrow extension types in table schema. Requires fragile sidecar properties that external Iceberg readers ignore. | Closed SQL type system; same sidecar-metadata friction in `domainMetadata` / table properties. | **First-class Arrow IPC schema** with `ARROW:extension:*` metadata (`hail.locus`, `hail.call`, `arrow.variable_shape_tensor`). |
| **Adding populated fields without full rewrites** | Not supported (must rewrite every Parquet file). | Not supported (must rewrite every Parquet file). | **Supported via aligned Field Groups** (writes only the new fields). |
| **Future containers (Vortex in Hail 3)** | Coupled to Parquet/ORC/Avro; adding a container requires years of spec ratification. | Coupled to Parquet; same spec inertia. | **Container-neutral** (`container` recorded per file in manifest). |
| **Out-of-the-box SQL/lakehouse ecosystem (BigQuery, Snowflake, Databricks, Spark)** | **Best-in-class.** | **Best-in-class.** | Needs either thin Arrow reader plugins or **zero-copy Iceberg/Delta metadata export** (Section 4). |

**Bottom line:** Adopting Iceberg or Delta natively would force Hail to build a custom wrapper manifest above them anyway (for `MatrixTable`, reference genomes, extension types, and partition bounds), while giving up catalog-less simplicity, zero-rewrite field additions, and Vortex readiness. Keeping #15949's manifest lightweight while borrowing the proven systems primitives from Iceberg and Delta avoids that dual-layer complexity.

---

## 3. Proposed Incremental Changes to #15949

These changes are ordered from low-risk, high-value pre-`1.0` fixes to larger capabilities that can be adopted incrementally without invalidating earlier design choices.

---

### Change 1: Atomic, Non-Destructive Commits & Optional Snapshot History
*Affects #15949 §2.1 (Commit protocol). Recommended **pre-1.0**.*

#### Current behavior in #15949
Section 2.1 requires a writer replacing a committed dataset to **delete `manifest.json` first**, before deleting or replacing any other file.

#### Motivating use cases & risks
* **Destructive crash window:** If an `overwrite=True` job fails mid-write (preempted worker, OOM, query bug), both the old dataset and the new dataset are gone.
* **Broken concurrent readers:** Readers opening the path during an overwrite see an uncommitted dataset; long-running readers that opened `manifest.json` *before* the overwrite fail mid-scan with `404 / FileNotFoundError` as old files are deleted.
* **Silent clobbering:** Two concurrent writers targeting the same path can race and interleave deletes/writes.

#### Proposed change
Because #15949 already gives every data file, globals file, and file table a unique UUID (making `manifest.json` the only fixed name) and requires readers to ignore unreferenced orphans (§2), making commits atomic requires minimal machinery:

1. **Write-before-swap:** Write all new UUID-named data files, globals, and file tables *without touching the existing `manifest.json` or old files*.
2. **Atomic root swap via storage preconditions (borrowed from Delta Lake):**
   * On create (`overwrite=False`): `PUT manifest.json` with `If-None-Match: *` (S3/Azure) or `ifGenerationMatch=0` (GCS); exclusive create on POSIX.
   * On replace/update (`overwrite=True` or incremental commit): record the generation/ETag of `manifest.json` at read time, then `PUT manifest.json` with `If-Match: <etag>` (S3/Azure) or `ifGenerationMatch=<gen>` (GCS). On POSIX, write `manifest-<uuid>.tmp` and `rename(2)` over `manifest.json`.
   * On precondition failure (`412`), fail fast (or retry optimistic validation for incremental appends).
3. **Optional snapshot archive & deferred GC:**
   * Optionally write an immutable copy of each manifest to `manifests/v<N>-<uuid>.json` and add an optional `"parent": "manifests/v<N-1>-<uuid>.json"` field (plus `"snapshot_id"` / `"timestamp_ms"`) to `manifest.json`.
   * Instead of deleting old files immediately after swap, retain prior snapshots for a grace window (or until an explicit `vacuum(older_than=...)` runs). Even without keeping history, delaying deletion of old files until *after* the atomic swap eliminates the destructive crash window completely.

#### Trade-offs & alternatives
* **Cost:** Temporarily uses up to 2× storage during a full overwrite (or until `vacuum` runs if snapshots are retained). Users on cloud buckets will eventually need a `vacuum` utility (or object lifecycle rule) to reclaim space from overwritten paths.
* **Alternative — Delta-style numbered log (`manifests/000000.json`, `000001.json`, ...):** Strictly append-only (never overwrites any object, compatible with WORM/object-lock buckets) and gives lock-free conflict detection on POSIX via `link(2)`/exclusive create. Downside: requires a `LIST` on open (or a `_latest` hint file that can lag). Given Hail's low commit frequency, atomic overwrite of `manifest.json` (1 `GET`, zero `LIST`) is simpler; a numbered `manifests/` log is only preferable if WORM bucket policies or heavy concurrent POSIX writes are required.

---

### Change 2: Monotonic Field IDs & ID-Based Schema Evolution
*Affects #15949 §3 (Schema consistency) and §4.6 (Field IDs). Recommended **pre-1.0**.*

#### Current behavior in #15949
* §4.6 assigns `PARQUET:field_id` depth-first starting at `1` on each write.
* §3 ("Schema consistency") requires every data file's `ARROW:schema` footer to match `manifest.json`'s `schema` identically (same fields, order, types, nullability, and IDs), and instructs readers to reject mismatches.

#### Motivating use cases
* **Metadata-only schema evolution:** Renaming a column, reordering fields, dropping a deprecated annotation, widening `int32 → int64` / `float32 → float64`, or adding a new nullable/defaulted field without rewriting terabytes of historical Parquet files.
* **Incremental row appends with evolved schemas:** Appending a new cohort batch that carries an extra field while older partitions remain untouched.
* **Prerequisite for Field Groups (Change 5):** Sidecar files storing a subset of fields *cannot* match the full component schema identically.

#### Proposed change
1. **Track `next_field_id` per component in `manifest.json`:**
   ```json
   "rows": {
     "schema": "<base64 Arrow IPC schema>",
     "next_field_id": 42,
     ...
   }
   ```
   Fresh writes still assign IDs `1..N` depth-first and set `next_field_id = N + 1`. Any subsequent evolution allocates new IDs starting from `next_field_id` and **never reuses dropped IDs** (preventing "zombie columns" if a dropped name is later re-added).
2. **Resolve by `PARQUET:field_id` on read:**
   * `manifest.json`'s `schema` remains authoritative for logical field names, order, types, and extension metadata.
   * Readers match columns in each Parquet file strictly by `PARQUET:field_id` (not column name or ordinal).
   * A `field_id` present in `manifest.json` but absent in an older data file evaluates to `null` (or an optional `initial_default` value recorded in Arrow field metadata, following Iceberg v3).
   * A `field_id` present in an older data file but absent from `manifest.json` (dropped column) is ignored.
   * Safe physical promotions (`int32 → int64`, `float32 → float64`) are upcast on read; incompatible type changes for an existing `field_id` are rejected.

#### Trade-offs & alternatives
* **Trade-off:** External readers opening a single raw `rows/part-*.parquet` file directly (bypassing `manifest.json`) will see the file's *original* column names from when it was written, not post-rename names. This is identical to Iceberg and Delta (`columnMapping`), and is mitigated by reading through a thin Hail manifest reader or compacting before raw-file export.
* **Alternative — Keep strict per-file schema identity:** Simpler readers, but guarantees that *every* rename, drop, or field addition triggers a full dataset rewrite. Given that #15949 already pays the cost of writing `PARQUET:field_id` everywhere, not using it for resolution leaves the main benefit on the table.

---

### Change 3: Two-Level Metadata Sharing via Sharded File Tables
*Affects #15949 §3 (`files` pointer) and §4.1 (File tables). Recommended **pre-1.0 schema shape** (trivial when shard count = 1).*

#### Current behavior in #15949
Each component (`rows`, `cols`, `entries`) in `manifest.json` points to a single file table (`"files": { "path": "...", "container": "parquet" }`).

#### Motivating use cases
* **Scaling `MatrixTable` entry metadata:** A biobank `MatrixTable` with 100,000 row partitions × 100 column blocks (e.g., 1M samples in blocks of 10k) has **10,000,000 entry files**—a ~300–500 MB `entries/files.parquet`.
* **Incremental appends without metadata write amplification:** Adding a new column block (say, 10k new samples) or appending new row partitions / updating a few partitions currently forces rewriting the entire 10M-row `entries/files.parquet` from scratch.
* **Coarse metadata pruning:** Selecting 1 column block across all 100k row partitions doesn't prune well inside a single Parquet file sorted by `(partition_index, block_index)` (every row group spans all `block_index` values).

#### Proposed change
Borrow **Iceberg's structural sharing** and **Delta V2's Parquet sidecar checkpoints**, collapsed into 2 tiers (no Avro, no separate Manifest List file):

Replace the single `"files"` object in `manifest.json` with a small JSON array of immutable Parquet file-table shards, each carrying lightweight range summaries:

```json
"entries": {
  "schema": "<base64 Arrow IPC schema>",
  "layout": "dense",
  "file_tables": [
    {
      "path": "entries/files-<uuid-1>.parquet",
      "container": "parquet",
      "partition_range": [0, 99999],
      "block_range": [0, 49],
      "file_count": 5000000
    },
    {
      "path": "entries/files-<uuid-2>.parquet",
      "container": "parquet",
      "partition_range": [0, 99999],
      "block_range": [50, 99],
      "file_count": 5000000
    }
  ]
}
```

* **Common case (freshly written table):** `file_tables` has **length 1**—zero extra hops, identical to #15949 today.
* **Appending a new column block or new row partitions:** Write one small new Parquet file table covering only the added files and append its descriptor to `file_tables` in `manifest.json`, reusing all existing shards untouched.
* **Updating a few partitions (Copy-on-Write):** Rewrite only the affected file-table shard(s), leaving untouched shards shared across snapshots.
* **Coarse pruning:** Queries selecting specific `partition_index` or `block_index` slices skip entire file-table shards using `partition_range` / `block_range` before opening them.
* Because update frequency is low, `file_tables` stays small (typically 1–50 entries, a few KB in `manifest.json`), and a periodic `compact_metadata()` can merge shards back into one.

#### Trade-offs & alternatives
* **Trade-off:** Readers union `file_tables` (and sort/merge by `partition_index` if shards cover disjoint partition ranges). Very minor complexity compared to Delta's log replay or Iceberg's 3-tier Avro tree.
* **Alternative — Full 3-tier Iceberg Manifest List:** Only pays off when a table accumulates hundreds or thousands of manifests from high-frequency streaming commits; unnecessary overhead for Hail's low-frequency batch updates.

---

### Change 4: Object-Store Path Sharding (Hash Prefixes)
*Clarifies #15949 §2 (Directory layout). **Zero spec-breaking reader change.***

#### Motivating use case
A 10M-file `MatrixTable` putting all entry files directly under `entries/part-<i>-block-<c>-<uuid>.parquet` shares a single key prefix:
* On **AWS S3**, per-prefix rate limits (3,500 PUT/s, 5,500 GET/s) throttle parallel writes and scans until S3 auto-splits prefixes—which fails or lags when keys start with monotonically ordered `part-00000...`.
* On **POSIX / Lustre / NFS**, millions of entries in one directory severely degrade filesystem performance.

#### Proposed change
Section 2 already states: *"Readers MUST NOT derive file names from the pattern above; they MUST use the paths in the manifest."*  
Make it explicit in §2 that writers MAY (and for large `MatrixTable`s SHOULD) inject a short deterministic or random hex prefix—e.g. `entries/<4-hex>/part-<i>-block-<c>-<uuid>.parquet` (analogous to Iceberg's `write.object-storage.enabled = true`). Because paths are opaque relative strings resolved via the file tables, readers require zero special handling.

---

### Change 5: Field Groups for Zero-Rewrite Field Additions
*Extends #15949 §3 and §4.1. High-value genomics differentiator; can be designed into `1.0` or added in `1.x`.*

#### Motivating use case
Adding **populated fields** to an existing dataset is one of the most common workflows in genomics: attaching new VEP/gnomAD/CADD/AlphaMissense annotations to a 1B-variant table, adding newly computed QC metrics, or appending new sample phenotypes.

* In both **Iceberg** and **Delta Lake**, adding a *populated* column requires **rewriting every Parquet file in the table** (re-reading and re-writing all existing columns).
* Meanwhile, `#15949` already splits a `MatrixTable`'s `rows` and `entries` into separate, row-aligned Parquet files per partition with identical row counts and row-group boundaries (§4.6.1).

#### Proposed change
Generalize a component's storage from *"1 data file per partition"* to **1 or more aligned Field Groups per partition** (using #15949's **Field** terminology, avoiding confusion with `MatrixTable` columns and column blocks—and generalizing naturally to `rows`, `cols`, or `entries` fields):

```json
"rows": {
  "schema": "<base64 Arrow IPC schema (all fields)>",
  "next_field_id": 55,
  "field_groups": [
    {
      "group_id": 0,
      "field_ids": [1, 2, 3, 4, 5],
      "file_tables": [ { "path": "rows/g0-files-<uuid>.parquet", ... } ]
    },
    {
      "group_id": 1,
      "field_ids": [42, 43, 44],
      "file_tables": [ { "path": "rows/g1-files-<uuid>.parquet", ... } ]
    }
  ]
}
```

**Invariants:**
* Every Field Group owns a **disjoint** subset of top-level `field_id`s.
* Within each `partition_index` (or `block_index` for `cols`), all Field Group files have **identical row counts and row order** (and SHOULD align row-group boundaries, or readers zip streams by row ordinal within the partition).
* Every Field Group file includes `internal_fields.row_id` (or relies on positional alignment within the partition).

**Payoff:**
* Adding 20 new annotation fields to a 100 TB table writes **only the new fields** as a new Field Group (`group_id: 1`) and atomically swaps `manifest.json`. Existing 100 TB of Parquet files remain untouched.
* Queries that project only base fields never open `group_id: 1`; queries that span both groups zip the two Parquet streams row-for-row with zero shuffle or hash join.

#### Trade-offs & alternatives
* **Trade-offs:**
  * Increases file count if many small field-addition commits accumulate → needs a periodic `compact()` to merge small Field Groups back into group 0.
  * **Breaks direct zero-copy Iceberg/Delta export** while a table has >1 Field Group (since Iceberg/Delta expect all fields of a row in a single Parquet file; see Section 4). Compacting to 1 Field Group restores zero-copy exportability.
  * Note: Adding a nested field *inside* an existing `struct` field either places the whole updated struct in a new Field Group (superseding the old struct's `field_id`) or requires sub-struct field splitting (more complex—starting with top-level field groups is much cleaner).
* **Alternative — Keep external annotation tables separate and join at query time:** Works well when both tables share sorted `(locus, alleles)` partitioning (shuffle-free merge join, even with bounded overlap!), and avoids multi-file complexity in the format. However, it pushes dataset management onto users (tracking N separate paths + keeping partitions aligned) and doesn't work for unkeyed tables or in-place `ht.annotate(...)` workflows.

---

### Change 6: Deletion Vectors (Optional Post-`1.0` Hook)
*Extends #15949 §4.1.1. Defer implementation until needed; reserve clean metadata room.*

#### Motivating use case
While deletions are rare relative to additions, genomics workflows occasionally want to filter out a subset of QC-failing variants or withdrawn samples from a 50 TB dataset without rewriting hundreds of terabytes of Parquet files.

#### Proposed approach
* **Default (v1):** Copy-on-Write on touched partitions—rewrite only the data files of partitions that actually lose rows, keeping all untouched partition data files by reference in the new file table. *(This works even with a single file table; Change 3 is only needed to avoid rewriting untouched file-table metadata shards.)* Skip Iceberg v2's equality-delete and position-delete Parquet files entirely—they add heavy read-path complexity and break external-engine simplicity.
* **Future hook (`1.x`):** Reserve an optional nullable `deletion_vector` struct column in the rows file table pointing to a compact **64-bit Roaring bitmap** (the exact design both Delta Lake and Iceberg v3 converged on) indexed by `position_in_partition` (`0..row_count-1`). Because dense entry files and Field Groups are row-aligned with the row file, **one Roaring bitmap per row partition automatically filters rows, Field Groups, and dense entries together**.

---

### Deferred Design Track: Sparse / VDS Layout & Row Lineage
*Intentionally left out of the core `1.0` format spec; tracked separately alongside `datafusion-sandbox` VDS combiner work.*

* **Sparse / VDS layout (`#15949` §4.3 `"layout": "long"` / future `kind: "vds"`):** Optimizing for VDS—where `alleles`, `variant_data`, and RLE-encoded `reference_data` naturally key on `locus: int64` rather than positional `__row_id`, and where allele identity (`allele_id` vs. numbered `LA`), row-major vs. tiled col-major entry ordering, and container choice (Parquet vs. Vortex) carry major performance tradeoffs—deserves its own dedicated design and benchmark track.
* **`1.0` guardrails to keep the door open:** Nothing in Changes 1–6 blocks a future VDS layout as long as `1.0` (1) keeps `manifest.json`'s `kind` and `layout` extensible, (2) scopes `#15949` §4.6.1's identical row-group boundary requirement strictly to `"layout": "dense"` (and Field Groups), and (3) keeps `file_tables` descriptors container-neutral (no Parquet-only row-group assumptions).
* **Persistent Row Lineage:** Iceberg v3 / Delta-style Row Lineage (`_lineage_id` + `_last_updated_snapshot` for incremental downstream change tracking across compactions) is orthogonal to `#15949`'s positional `__row_id` and can be added later as an optional manifest feature if incremental change tracking becomes a priority.

---

## 4. Interoperability: Zero-Copy Iceberg / Delta Export & External Engines

A major concern with building a Hail-native format is ecosystem isolation—avoiding a repeat of Hail 2's opaque native format. The proposed architecture addresses external access on three tiers:

### Tier 1: Direct Arrow-Native Interop (DataFusion, DuckDB, Polars, PyArrow)
Because the logical contract is an Arrow IPC schema over standard Parquet files, a small, zero-JVM Rust core (which Hail 3's DataFusion engine already needs) with thin Python bindings can expose any `hail-columnar` dataset directly as:
* a DataFusion `TableProvider` (with full partition-bound pruning and pushdown),
* a `pyarrow.dataset` / Arrow C Data Interface stream (consumable zero-copy by DuckDB and Polars).

### Tier 2: Zero-Copy Metadata-Only Export to Iceberg and Delta Lake
Following the pattern popularized by **Databricks UniForm** and **Apache XTable**, a single copy of immutable Parquet data files on object storage can be exposed simultaneously under multiple table formats simply by writing thin metadata pointers.

Because #15949 already enforces:
* standard Parquet 3-level `LIST` and `MAP` encodings (§4.6),
* `STRING` logical types and zstd compression (§4.6),
* `PARQUET:field_id` on every schema node matching Arrow/Iceberg/Delta conventions (§4.6), and
* standard physical storage types (`int64`, `int32`, `bool`, `struct`, `list`) underneath all Hail extension types (§5),

a lightweight publisher (e.g., `ht.publish_iceberg(catalog, table_name)` or `ht.write_delta_metadata()`) can emit an Iceberg `metadata.json` + Avro manifests or a `_delta_log/000000.json` pointing directly at the existing `rows/part-*.parquet` files—**with zero data copying**. This makes published Hail tables immediately queryable from BigQuery BigLake, Snowflake, Databricks, Trino, and Spark.

#### Exact compatibility boundaries for zero-copy export
Note five clear boundaries where zero-copy works vs. requires a compaction/conversion step:

1. **Arrow extension types degrade gracefully to storage types:** External SQL engines reading via Iceberg/Delta will see `locus<RG>` as `BIGINT` (`(contig_idx << 32) | pos`, still preserving genomic sort order!) and `call` as `INT`, rather than Hail extension types. Exporting optional SQL helper views (or a tiny contigs lookup table) makes those immediately ergonomic in SQL.
2. **Field Groups (Change 5):** Zero-copy Iceberg/Delta export requires **1 Field Group** (all fields of a row in one Parquet file). Tables with multiple Field Groups must be compacted to 1 group before zero-copy publishing (unless/until Iceberg v4 standardizes column families).
3. **Non-Parquet containers (Vortex):** Zero-copy Iceberg/Delta export only applies to `container: "parquet"` files; Vortex files written by Hail 3 would need materialization to Parquet to be published to Iceberg/Delta.
4. **Deletion Vectors (Change 6):** If DVs are ever added, zero-copy export can either translate the Roaring bitmaps directly into Iceberg v3 Puffin DVs / Delta DV files (same Roaring64 format!) or compact first for v2 compatibility.
5. **`MatrixTable` components:** A `MatrixTable`'s `rows`, `cols`, and `entries` components can be exposed individually as separate Iceberg/Delta tables (joined on `__row_id` and `__col_idx`), though BigQuery/Snowflake obviously won't understand Hail's 2D `MatrixTable` semantics natively.

### Tier 3: First-Class Iceberg / Delta Import & Export in Hail 3
In the reverse direction, Hail 3 (via DataFusion + `iceberg-rust` / `delta-rs`) should support reading and writing external Iceberg and Delta tables as standard I/O connectors (just like VCF, BGEN, and Parquet today), making it painless to pull clinical/phenotype tables from enterprise lakehouses into Hail.

---

## 5. Recommended Phasing & Open Questions

### Suggested Sequencing

| Phase | Changes | Why this phase? |
|---|---|---|
| **Before `1.0` freeze** | **#1** Atomic conditional-PUT swap of `manifest.json`<br>**#2** `next_field_id` + `field_id`-based reader resolution<br>**#3** `file_tables` array in `manifest.json` (len 1 by default)<br>**#4** Allow hash-prefixed data paths | Small spec delta right now, prevents breaking `1.0` compatibility later, eliminates destructive overwrite window, and unblocks all future incremental features. |
| **Near-term `1.0` / `1.1`** | **#5** Top-level Field Groups<br>**Zero-copy Iceberg/Delta publisher** (for `Table` / single-group Parquet)<br>Thin Rust/Arrow reader for DataFusion / DuckDB / Polars | Delivers the biggest genomics-specific win (zero-rewrite annotation additions) alongside enterprise lakehouse interop. |
| **When sparse VDS / QC filtering demands it** | **#6** Optional per-partition Roaring-bitmap Deletion Vectors<br>Sparse / VDS layout *(separate design track)*<br>Optional snapshot history / `vacuum` & Row Lineage | Keeps `1.0` simple and avoids prematurely locking in sparse/VDS layout choices before `datafusion-sandbox` benchmarks validate them. |

### Open Questions for the Team
1. **Commit history vs. single-snapshot swap:** Do we want `1.0` to include archived `manifests/v<N>-<uuid>.json` + `vacuum` right away (protecting long-running readers during overwrites and enabling rollback), or start with write-then-atomic-swap + post-swap cleanup?
2. **Field Groups in `1.0` vs. `1.1`:** Is zero-rewrite annotation addition (`ht.annotate(...)` writing a sidecar Field Group) a day-1 Hail 3 requirement, or should `1.0` keep 1 file per partition and reserve `field_groups` for `1.1`?
3. **Zero-copy Iceberg vs. Delta priority:** Between Iceberg (BigQuery BigLake, Snowflake, Trino) and Delta Lake (Databricks, Fabric), which external ecosystem matters most to our users first for zero-copy metadata publishing?
