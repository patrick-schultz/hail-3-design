"""bench.py hail2|parquet|vortex THREADS DIR: time the pipelines, and save what each one gave.

The prototype is named by the format of the files it reads."""

import json
import os
import statistics
import sys
import time

import pipelines

REPEATS = 5

system, threads, directory = sys.argv[1], int(sys.argv[2]), sys.argv[3]
if system != "hail2":
    # Read when Hail starts, so set before it does.
    os.environ["TOKIO_WORKER_THREADS"] = str(threads)
    os.environ["DATAFUSION_EXECUTION_TARGET_PARTITIONS"] = str(threads)
    import hail as hl

    path = f"{directory}/{system}.mt"

    # Arrow batches, because making Python values takes longer than the pipeline.
    def run(table):
        return table._table.collect()

    def values(batches):
        return [list(row.values()) for batch in batches for row in batch.to_pylist()]
else:
    import hail as hl

    conf = {"spark.driver.memory": "12g", "spark.hadoop.fs.file.impl": "NoForkLocal"}
    log = f"{directory}/hail2-{threads}.log"
    hl.init(master=f"local[{threads}]", quiet=True, log=log, spark_conf=conf)
    path = f"{directory}/hail2.mt"

    def run(table):
        return table.collect()

    def values(rows):
        return [list(row.values()) for row in rows]


mt = hl.read_matrix_table(path)
for pipeline in pipelines.ALL:
    times = []
    for _ in range(REPEATS + 1):
        start = time.perf_counter()
        result = run(pipeline(hl, mt))
        times.append(time.perf_counter() - start)
    with open(f"{directory}/{system}-{pipeline.__name__}.json", "w") as file:
        json.dump(values(result), file)
    first, *warm = times
    # To a file, because Spark's progress bar shares the lines of the terminal.
    with open(f"{directory}/results.txt", "a") as file:
        print(
            f"{system:7} {threads:2} {pipeline.__name__:15}"
            f" median {statistics.median(warm):.3f} min {min(warm):.3f} max {max(warm):.3f}"
            f" (first {first:.3f})",
            file=file,
        )
