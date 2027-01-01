"""convert.py DIR: write the Parquet datasets of `generate.py` for Hail 2, a partition per file."""

import sys

from pyspark.sql import SparkSession

import hail as hl

directory = sys.argv[1]
out = f"{directory}/hail2.mt"
conf = {
    "spark.driver.memory": "12g",
    # A partition for each file.
    "spark.sql.files.maxPartitionBytes": "4m",
    "spark.sql.files.openCostInBytes": "4m",
}
hl.init(master="local[12]", quiet=True, log=out + ".log", spark_conf=conf)
spark = SparkSession.builder.getOrCreate()


def table(name, *fields):
    rows = spark.read.parquet(f"{directory}/parquet.{name}/row").select(*fields)
    return hl.Table.from_spark(rows).key_by(fields[0])


table("genes", "name", "score").write(f"{directory}/hail2.genes", overwrite=True)
table("sites", "position", "score").write(f"{directory}/hail2.sites", overwrite=True)
ht = table("mt", "position", "gene", "GT", "DP", "GQ")
n_cols = hl.eval(hl.len(ht.GT.take(1)[0]))
cols = [hl.Struct(s=f"S{i:05}") for i in range(n_cols)]


def entry(x):
    call = hl.unphased_diploid_gt_index_call(hl.bit_rshift(x[0], 3))
    return hl.struct(GT=call, DP=x[1], GQ=x[2])


ht = ht.select("gene", entries=hl.zip(ht.GT, ht.DP, ht.GQ).map(entry))
ht = ht.annotate_globals(cols=hl.literal(cols, "array<struct{s: str}>"))
ht._unlocalize_entries("entries", "cols", ["s"]).write(out, overwrite=True)
mt = hl.read_matrix_table(out)
print(mt.count(), mt.n_partitions())
