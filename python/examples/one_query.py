"""The query of docs/topics/one-query.html, on a small generated dataset.

    uv run python examples/one_query.py DIRECTORY

writes the dataset in the directory, and prints every stage of the query and the first results.
"""

import os
import random
import sys
from pathlib import Path

import pyarrow as pa

import hail as hl

N_VARIANTS, N_SAMPLES = 4000, 300


def call(j, k):
    """An unphased diploid call, as Hail packs it."""
    return (k * (k + 1) // 2 + j) << 3 | 2 << 1


def generate(path):
    """Variants in four files. A third of them have half of their calls."""
    rng = random.Random(0)
    samples = [{"s": f"S{i:03}", "pop": rng.choice(["EUR", "AFR"])} for i in range(N_SAMPLES)]
    variants = []
    for i in range(N_VARIANTS):
        rate = rng.choice([0.5, 0.97, 1.0])
        called = [rng.random() < rate for _ in samples]
        variants.append(
            {
                "position": i * 10,
                "rsid": f"rs{i}",
                "AF": rng.choice([0.001, 0.02, 0.3]),
                "GT": [call(0, rng.randrange(2)) if x else None for x in called],
                "DP": [rng.randrange(60) if x else None for x in called],
                "GQ": [rng.randrange(99) if x else None for x in called],
            }
        )
    ints = pa.list_(pa.int32())
    fields = {"position": pa.int32(), "rsid": pa.string(), "AF": pa.float64()}
    schema = pa.schema({**fields, "GT": ints, "DP": ints, "GQ": ints})
    table = pa.Table.from_pylist(variants, schema=schema)
    hl.write_matrix_table(
        path,
        pa.Table.from_batches(table.to_batches(max_chunksize=N_VARIANTS // 4)),
        pa.Table.from_pylist(samples),
        entries=["GT", "DP", "GQ"],
        row_key=["position"],
        col_key=["s"],
        calls=["GT"],
    )


def main():
    # A task for each file of variants, on every machine. By default there is one for each core, and
    # files are cut by bytes, which leaves some tasks of so small a dataset with nothing to read.
    os.environ["DATAFUSION_EXECUTION_TARGET_PARTITIONS"] = "4"
    os.environ["DATAFUSION_OPTIMIZER_REPARTITION_FILE_SCANS"] = "false"
    path = Path(sys.argv[1]) / "one_query.mt"
    if not path.exists():
        generate(path)

    mt = hl.read_matrix_table(path)
    mt = mt.filter_rows(mt.AF > 0.01)
    mt = mt.annotate_rows(call_rate=hl.agg.fraction(hl.is_defined(mt.GT)))
    mt = mt.filter_rows(mt.call_rate > 0.95)
    mt = mt.annotate_cols(mean_dp=hl.agg.mean(mt.DP))

    print(mt.cols().explain(physical=True))
    print("\n=== results")
    for sample in mt.cols().collect()[:3]:
        print(sample)


if __name__ == "__main__":
    main()
