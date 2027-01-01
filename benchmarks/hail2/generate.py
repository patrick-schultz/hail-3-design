"""generate.py DIR: write generated data for Hail 3, once as Parquet and once as Vortex files.

There are genotypes with GT, DP and GQ, a small table of genes, and a large one of sites."""

import sys

import numpy as np
import pyarrow as pa

import hail as hl

FILES, ROWS, COLS = 96, 512, 4000  # the rows are per file
SPACING = 1000  # positions from one row to the next
GENE = 20  # rows in a gene
SITES = 0.5  # of the positions, that the large table has


rng = np.random.default_rng(0)
offsets = pa.array(np.arange(ROWS + 1, dtype="i4") * COLS)
batches = []
for file in range(FILES):
    af = np.clip(rng.beta(0.2, 5, ROWS), 1e-4, 0.5)[:, None]
    called = rng.choice([0.90, 0.97, 0.995], ROWS, p=[0.1, 0.3, 0.6])[:, None]
    u = rng.random((ROWS, COLS), dtype="f4")
    alts = (u < 2 * af * (1 - af) + af * af).astype("i4") + (u < af * af)
    dp = rng.poisson(30, (ROWS, COLS)).astype("i4")
    gq = np.clip(dp * 3 + rng.integers(-15, 16, (ROWS, COLS), dtype="i4"), 0, 99)
    missing = (rng.random((ROWS, COLS), dtype="f4") > called).ravel()
    row = np.arange(file * ROWS, (file + 1) * ROWS, dtype="i4")
    fields = [pa.array(row * SPACING), pa.array([f"G{i:05}" for i in row // GENE])]
    # A diploid call as Hail 2 packs it.
    entries = [
        pa.ListArray.from_arrays(offsets, pa.array(x.ravel().astype("i4"), mask=missing))
        for x in (alts << 3 | 4, dp, gq)
    ]
    batches.append(
        pa.RecordBatch.from_arrays(
            [*fields, *entries], names=["position", "gene", "GT", "DP", "GQ"]
        )
    )


def scores(n):
    return pa.array(rng.integers(0, 1000, n) / 1000)


names = [f"G{i:05}" for i in range(FILES * ROWS // GENE + 1)]
genes = pa.table({"name": names, "score": scores(len(names))})
sites = []
for file in range(FILES):
    some = np.flatnonzero(rng.random(ROWS * SPACING, dtype="f4") < SITES) + file * ROWS * SPACING
    sites.append(pa.table({"position": some.astype("i4"), "score": scores(len(some))}))
sites = pa.concat_tables(sites)

for format in ["parquet", "vortex"]:
    hl.write_matrix_table(
        f"{sys.argv[1]}/{format}.mt",
        pa.Table.from_batches(batches),
        pa.table({"s": [f"S{i:05}" for i in range(COLS)]}),
        entries=["GT", "DP", "GQ"],
        row_key=["position"],
        col_key=["s"],
        calls=["GT"],
        format=format,
    )
    hl.write_table(f"{sys.argv[1]}/{format}.genes", genes, key=["name"], format=format)
    hl.write_table(f"{sys.argv[1]}/{format}.sites", sites, key=["position"], format=format)
