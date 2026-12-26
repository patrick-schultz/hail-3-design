"""generate.py OUT SAMPLES STRIPS ROWS_PER_BLOCK: write a generated VDS with LGT and DP."""

import sys

import numpy as np
import pyarrow as pa

import hail as hl

ROWS = 4096  # in a strip
SPACING = 100  # loci from one row to the next
CALLED = 0.02  # of the cells
COVERED = 0.9  # of the genome of each sample

path = sys.argv[1]
samples, strips, rows_per_block = map(int, sys.argv[2:])
rng = np.random.default_rng(0)
rows = ROWS * strips
length = rows * SPACING
block = rows_per_block * SPACING

locus = pa.table({"locus": np.arange(rows, dtype="i4") * SPACING + 1})
cells = np.concatenate(
    [
        np.flatnonzero(rng.random((ROWS, samples), dtype="f4") < CALLED) + strip * ROWS * samples
        for strip in range(strips)
    ]
)
calls = {
    "row": cells // samples,
    "col": cells % samples,
    # 0/1 and 1/1 as Hail 2 packs them.
    "LGT": rng.choice(np.array([12, 20], "i4"), len(cells)),
    "DP": rng.integers(0, 60, len(cells), dtype="i4"),
}
# Each sample has its blocks at the same loci, but not the same ones left out.
starts = np.arange(1, length + 1, block, dtype="i4")
kept = np.flatnonzero(rng.random((samples, len(starts)), dtype="f4") < COVERED)
start = starts[kept % len(starts)]
blocks = {
    "col": kept // len(starts),
    "start": start,
    "end": np.minimum(start + block, length + 1).astype("i4"),
    "DP": rng.integers(0, 60, len(kept), dtype="i4"),
}
hl.vds.write_vds(
    path,
    pa.concat_tables([locus.slice(strip * ROWS, ROWS) for strip in range(strips)]),
    pa.table({"s": [f"S{i:06}" for i in range(samples)]}),
    pa.table(calls),
    pa.table(blocks),
    contig=("chr1", length),
    row_key=["locus"],
    col_key=["s"],
    calls=["LGT"],
)
print(f"{path}: {rows} rows, {samples} samples, {len(cells)} calls, {len(kept)} blocks")
