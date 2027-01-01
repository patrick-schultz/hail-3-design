"""generate.py OUT SAMPLES [SPARSE]: write a generated VDS, and the same data for `convert.py`.

With SPARSE, such as 4, a sample has a quarter of the calls, and blocks that are four times as long.
"""

import os
import sys

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

import hail as hl

out, SAMPLES = sys.argv[1], int(sys.argv[2])
SPARSE = int(sys.argv[3]) if len(sys.argv) > 3 else 1

STRIPS, ROWS = 8, 4096  # the rows are per strip
SPACING = 25  # loci from one row to the next
BLOCK = 250 * SPARSE  # loci in a block, on average
EXONS, EXON = 400, 150
ALTS = [["G"], ["C"], ["AT"], ["*"], ["G", "T"], ["G", "AT", "*"]]
OFTEN = [0.6, 0.25, 0.05, 0.02, 0.05, 0.03]

os.makedirs(f"{out}/hail2/calls")
os.makedirs(f"{out}/hail2/blocks")
rng = np.random.default_rng(0)
rows = STRIPS * ROWS
length = rows * SPACING
loci = np.arange(rows, dtype="i4") * SPACING + 1
kinds = rng.choice(len(ALTS), rows, p=OFTEN)
n_alts = np.array([len(alts) for alts in ALTS])[kinds]
# Most alleles are rare, and a few are common. The mean is 2%.
rate = np.clip(rng.beta(0.1, 5, rows), 0.2 / SAMPLES, 0.5) / SPARSE

calls, blocks = [], []
for strip in range(STRIPS):
    row, col = np.nonzero(
        rng.random((ROWS, SAMPLES), dtype="f4") < rate[strip * ROWS :][:ROWS, None]
    )
    row += strip * ROWS
    count = len(row)
    # One allele or two, by their places in the row, as `LA` and an `LGT` that reads it.
    first = 1 + (rng.random(count) * n_alts[row]).astype("i4")
    both = (first < n_alts[row]) & (rng.random(count) < 0.2)
    local = np.stack([np.zeros(count, "i4"), first, first + 1], 1)
    held = np.stack([np.ones(count, bool), np.ones(count, bool), both], 1)
    alleles = pa.ListArray.from_arrays(
        pa.array(np.append(0, np.cumsum(held.sum(1))).astype("i4")), pa.array(local[held])
    )
    # 0/1 and 1/1, or 1/2, as Hail 2 packs them.
    call = np.where(both, 4 << 3 | 4, np.where(rng.random(count) < 0.8, 1 << 3 | 4, 2 << 3 | 4))
    fields = {"row": row, "col": col, "LGT": call.astype("i4"), "LA": alleles}
    fields |= {"GQ": rng.integers(0, 100, count, "i4"), "DP": rng.integers(0, 60, count, "i4")}
    calls.append(pa.table(fields))
for sample in range(SAMPLES):
    lengths = rng.integers(1, 2 * BLOCK, 3 * length // BLOCK, "i4")
    ends = np.cumsum(lengths) + 1
    starts = ends - lengths
    kept = (starts <= length) & (rng.random(len(starts)) < 0.9)
    count = kept.sum()
    fields = {"col": np.full(count, sample), "start": starts[kept].astype("i4")}
    fields |= {"end": np.minimum(ends[kept], length + 1).astype("i4")}
    fields |= {"GQ": rng.integers(0, 100, count, "i4"), "DP": rng.integers(0, 60, count, "i4")}
    blocks.append(pa.table(fields))
calls, blocks = pa.concat_tables(calls), pa.concat_tables(blocks).combine_chunks()

table = pa.table({"locus": loci, "alleles": pa.array([["A", *ALTS[kind]] for kind in kinds])})
hl.vds.write_vds(
    f"{out}/vds",
    pa.concat_tables([table.slice(strip * ROWS, ROWS) for strip in range(STRIPS)]),
    pa.table({"s": [f"S{i:06}" for i in range(SAMPLES)]}),
    calls,
    blocks,
    contig=("chr1", length),
    row_key=["locus", "alleles"],
    col_key=["s"],
    calls=["LGT"],
)
starts = np.arange(EXONS, dtype="i4") * (length // EXONS) + 100
exons = pa.table({"start": starts, "end": starts + EXON})
pq.write_table(exons, f"{out}/exons.parquet")


def write(directory, keys, table, at):
    """A file for each strip, with a row for each key, and lists of what its samples have."""
    at = np.asarray(at)
    fields = [name for name in table.column_names if name not in ("row", "start")]
    for strip in range(STRIPS):
        of_strip = np.flatnonzero(at // (len(keys) // STRIPS) == strip)
        some, first = np.unique(at[of_strip], return_index=True)
        offsets = pa.array(np.append(first, len(of_strip)).astype("i4"))
        part = table.take(of_strip).combine_chunks()
        lists = {name: pa.ListArray.from_arrays(offsets, part[name].chunk(0)) for name in fields}
        of_rows = keys.take(some)
        names = of_rows.column_names
        lists |= {name: of_rows[name] for name in names}
        pq.write_table(pa.table(lists), f"{out}/hail2/{directory}/{strip}.parquet")


write("calls", table, calls, calls["row"])
blocks = blocks.take(np.lexsort((blocks["col"], blocks["start"])))
places = np.asarray(blocks["start"]) - 1
write("blocks", pa.table({"locus": np.arange(length, dtype="i4") + 1}), blocks, places)
print(f"{rows} rows, {SAMPLES} samples, {len(calls)} calls, {len(blocks)} blocks")
