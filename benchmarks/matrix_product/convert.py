"""convert.py H3 H2: write a matrix table with GT for Hail 2, with a partition per file."""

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
ht = hl.Table.from_spark(rows.select("i", "GT")).key_by("i")
samples = hl.eval(hl.len(ht.GT.take(1)[0]))


def entry(call):
    return hl.struct(GT=hl.unphased_diploid_gt_index_call(hl.bit_rshift(call, 3)))


ht = ht.select(entries=ht.GT.map(entry))
cols = [hl.Struct(s=f"S{i:06}") for i in range(samples)]
ht = ht.annotate_globals(cols=hl.literal(cols, "array<struct{s: str}>"))
ht._unlocalize_entries("entries", "cols", ["s"]).write(out, overwrite=True)
mt = hl.read_matrix_table(out)
print(mt.count(), mt.n_partitions())
