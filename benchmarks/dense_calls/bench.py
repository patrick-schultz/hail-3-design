"""bench.py VDS THREADS [OUT]: time the mean depth of each row over dense calls, and write it."""

import os
import resource
import statistics
import sys
import time

import pyarrow as pa
import pyarrow.parquet as pq

REPEATS = 5

path, threads, *out = sys.argv[1:]
# Read when Hail starts, so set before it does.
os.environ["TOKIO_WORKER_THREADS"] = threads
os.environ["DATAFUSION_EXECUTION_TARGET_PARTITIONS"] = threads
import hail as hl  # noqa: E402

mt = hl.vds.to_dense_mt(hl.vds.read_vds(path))
table = mt.annotate_rows(mean=hl.agg.mean(mt.DP)).rows()
times = []
for _ in range(REPEATS + 1):
    start = time.perf_counter()
    batches = table._table.collect()
    times.append(time.perf_counter() - start)
batches = list(batches)
check = sum(mean for batch in batches for mean in batch.to_pydict()["mean"])
times = times[1:]
peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / (
    1e9 if sys.platform == "darwin" else 1e6
)
print(
    f"plan  {threads:>2} median {statistics.median(times):.3f} min {min(times):.3f}"
    f" max {max(times):.3f} (peak {peak:.2f} GB, check {check:.6f})"
)
for file in out:
    pq.write_table(pa.Table.from_batches(batches).select(["locus", "mean"]), file)
