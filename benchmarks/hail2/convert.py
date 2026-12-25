"""convert.py H3 H2: write a Hail 3 matrix table as a Hail 2 one, a partition per file."""

import sys

from pyspark.sql import SparkSession

import hail as hl

source, out = sys.argv[1:]
conf = {
    "spark.driver.memory": "12g",
    # A partition for each file.
    "spark.sql.files.maxPartitionBytes": "4m",
    "spark.sql.files.openCostInBytes": "4m",
}
hl.init(master="local[12]", quiet=True, log=out + ".log", spark_conf=conf)
rows = SparkSession.builder.getOrCreate().read.parquet(source + "/row")
ht = hl.Table.from_spark(rows.select("position", "GT", "DP", "GQ")).key_by("position")
n_cols = hl.eval(hl.len(ht.GT.take(1)[0]))
cols = [hl.Struct(s=f"S{i:05}") for i in range(n_cols)]


def entry(x):
    call = hl.unphased_diploid_gt_index_call(hl.bit_rshift(x[0], 3))
    return hl.struct(GT=call, DP=x[1], GQ=x[2])


ht = ht.select(entries=hl.zip(ht.GT, ht.DP, ht.GQ).map(entry))
ht = ht.annotate_globals(cols=hl.literal(cols, "array<struct{s: str}>"))
ht._unlocalize_entries("entries", "cols", ["s"]).write(out, overwrite=True)
mt = hl.read_matrix_table(out)
print(mt.count(), mt.n_partitions())
