"""hail2.py MT THREADS java|accelerate: time the genetic relatedness matrix of Hail 2."""

import statistics
import sys
import time

import hail as hl

path, threads, blas = sys.argv[1:]
# A product in Java takes minutes, and its times hardly differ.
REPEATS = 3 if blas == "accelerate" else 1
name = {"java": "com.github.fommil.netlib.F2jBLAS", "accelerate": "AccelerateBlas"}[blas]
conf = {
    "spark.driver.memory": "16g",
    "spark.hadoop.fs.file.impl": "NoForkLocal",
    "spark.driver.extraJavaOptions": f"-Dcom.github.fommil.netlib.BLAS={name}",
}
log = f"{path}.hail2-{threads}-{blas}.log"
hl.init(master=f"local[{threads}]", quiet=True, log=log, spark_conf=conf)
used = hl.current_backend()._jvm.com.github.fommil.netlib.BLAS.getInstance().getClass().getName()
assert used == name, used

mt = hl.read_matrix_table(path)
times = []
for _ in range(REPEATS + 1):
    start = time.perf_counter()
    # The call itself writes the standardized calls to a file.
    found = hl.genetic_relatedness_matrix(mt.GT).to_numpy()
    times.append(time.perf_counter() - start)
first, *warm = times
print(
    f"hail 2 {blas} {threads:>2} median {statistics.median(warm):.3f} min {min(warm):.3f}"
    f" max {max(warm):.3f} (first {first:.3f}, check {found[1, 0]:.12f})",
    flush=True,
)
