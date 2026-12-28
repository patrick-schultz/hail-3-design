"""bench.py MT THREADS [blocks]: time the genetic relatedness matrix, by either plan."""

import os
import resource
import statistics
import sys
import time

REPEATS = 5

path, threads, *plan = sys.argv[1:]
# Read when Hail starts, so set before it does.
os.environ["TOKIO_WORKER_THREADS"] = threads
os.environ["DATAFUSION_EXECUTION_TARGET_PARTITIONS"] = threads
os.environ["RAYON_NUM_THREADS"] = threads
import hail as hl  # noqa: E402

if plan == ["blocks"]:
    hl.init(task_memory=1)  # so that no result fits a task

matrix = hl.genetic_relatedness_matrix(hl.read_matrix_table(path).GT)
times = []
for _ in range(REPEATS + 1):
    start = time.perf_counter()
    found = matrix.to_numpy()
    times.append(time.perf_counter() - start)
times = times[1:]
unit = 1e9 if sys.platform == "darwin" else 1e6
peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / unit
print(
    f"{'blocks' if plan else 'plan':<7}{threads:>2} median {statistics.median(times):.3f}"
    f" min {min(times):.3f} max {max(times):.3f} (peak {peak:.2f} GB, check {found[1, 0]:.12f})"
)
