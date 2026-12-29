"""hail2.py THREADS DIR: time the methods of Hail 2, and write what each one gives."""

import statistics
import sys
import time

import hail as hl

threads, directory = int(sys.argv[1]), sys.argv[2]
# One thread takes minutes, and its times hardly differ.
REPEATS = 3 if threads > 1 else 1
conf = {"spark.driver.memory": "12g"}
log = f"{directory}/hail2-{threads}.log"
hl.init(master=f"local[{threads}]", quiet=True, log=log, spark_conf=conf)
vds = hl.vds.read_vds(f"{directory}/h2.vds")
intervals = hl.read_table(f"{directory}/exons.ht")


def named(result, tuples):
    """The outputs by name, with a name for each threshold of a tuple."""
    values = {name: result[name] for name in result if name not in tuples}
    for name, (prefix, thresholds) in tuples.items():
        values |= {f"{prefix}_{x}": result[name][i] for i, x in enumerate(thresholds)}
    return values


def sample_qc():
    table = hl.vds.sample_qc(vds)
    over = "bases_over_gq_threshold", "bases_over_dp_threshold"
    tuples = {over[0]: ("gq", (0, 20, 60)), over[1]: ("dp", (0, 1, 10, 20, 30))}
    return table, lambda: table.select(**named(table.row_value, tuples))


def interval_coverage():
    mt = hl.vds.interval_coverage(vds, intervals)
    tuples = {}
    for x, thresholds in (("gq", (0, 10, 20)), ("dp", (0, 1, 10, 20, 30))):
        tuples[f"bases_over_{x}_threshold"] = (x, thresholds)
        tuples[f"fraction_over_{x}_threshold"] = (f"part_{x}", thresholds)

    # A list of what the samples have for each output, as the prototype gives it.
    def lists():
        ht = mt.localize_entries("e", "c")
        names = named(ht.e[0], tuples)
        ht = ht.annotate(e=ht.e.map(lambda e: hl.struct(**named(e, tuples))))
        ht = ht.key_by(start=ht.interval.start.position)
        return ht.select(**{name: ht.e[name] for name in names})

    return mt, lists


for method in (sample_qc, interval_coverage):
    data, flat = method()
    # Neither gives the values to Python, which would take longer than to compute them.
    run = data._force_count_rows if isinstance(data, hl.MatrixTable) else data._force_count
    times = []
    for _ in range(REPEATS + 1):
        start = time.perf_counter()
        run()
        times.append(time.perf_counter() - start)
    first, *warm = times
    print(
        f"{method.__name__:17} hail 2 {threads:2} threads: median {statistics.median(warm):.3f}"
        f" min {min(warm):.3f} max {max(warm):.3f} (first {first:.3f})",
        flush=True,
    )
    if threads > 1:
        out = f"{directory}/hail2-{method.__name__}.parquet"
        flat().to_spark().write.mode("overwrite").parquet(out)
