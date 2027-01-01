"""generate.py DIR: write generated genotypes with GT, DP and GQ as two Hail 3 matrix tables.

One is of Parquet files and one of Vortex files."""

import sys

import numpy as np
import pyarrow as pa

import hail as hl

FILES, ROWS, COLS = 96, 512, 4000  # the rows are per file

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
    position = pa.array(np.arange(file * ROWS, (file + 1) * ROWS, dtype="i4"))
    # A diploid call as Hail 2 packs it.
    entries = [
        pa.ListArray.from_arrays(offsets, pa.array(x.ravel().astype("i4"), mask=missing))
        for x in (alts << 3 | 4, dp, gq)
    ]
    batches.append(
        pa.RecordBatch.from_arrays([position, *entries], names=["position", "GT", "DP", "GQ"])
    )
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
