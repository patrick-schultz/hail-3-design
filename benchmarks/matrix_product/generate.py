"""generate.py OUT SAMPLES FILES: write a generated matrix table with GT, in files of 256 rows."""

import sys

import numpy as np
import pyarrow as pa

import hail as hl

ROWS = 256  # in a file
CALLED = 0.98  # of the entries

path = sys.argv[1]
samples, files = map(int, sys.argv[2:])
rng = np.random.default_rng(0)
# 0/0, 0/1 and 1/1 as Hail 2 packs them.
CALLS = np.array([4, 12, 20], "i4")
batches = []
for file in range(files):
    frequency = rng.uniform(0.05, 0.5, (ROWS, 1))
    n_alt = rng.binomial(2, frequency, (ROWS, samples))
    calls = pa.array(CALLS[n_alt].ravel(), mask=rng.random(ROWS * samples) >= CALLED)
    offsets = np.arange(ROWS + 1, dtype="i4") * samples
    rows = np.arange(ROWS, dtype="i4") + file * ROWS
    batches.append(pa.table({"i": rows, "GT": pa.ListArray.from_arrays(offsets, calls)}))
hl.write_matrix_table(
    path,
    pa.concat_tables(batches),
    pa.table({"s": [f"S{i:06}" for i in range(samples)]}),
    entries=["GT"],
    row_key=["i"],
    col_key=["s"],
    calls=["GT"],
)
print(f"{path}: {files * ROWS} rows, {samples} samples")
