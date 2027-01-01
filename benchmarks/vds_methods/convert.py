"""convert.py DIR SAMPLES: write what `generate.py` made for Hail 2, with a partition per strip."""

import sys

from pyspark.sql import SparkSession

import hail as hl

directory, SAMPLES = sys.argv[1], int(sys.argv[2])
conf = {
    "spark.driver.memory": "12g",
    # A partition for each file.
    "spark.sql.files.maxPartitionBytes": "4m",
    "spark.sql.files.openCostInBytes": "4m",
}
hl.init(master="local[8]", quiet=True, log=f"{directory}/convert.log", spark_conf=conf)
spark = SparkSession.builder.getOrCreate()


def matrix_table(name, entry, keys):
    ht = hl.Table.from_spark(spark.read.parquet(f"{directory}/hail2/{name}"))
    ht = ht.annotate(locus=hl.locus("chr1", ht.locus, "GRCh38"))
    ht = ht.key_by(*keys)
    count = hl.len(ht.col)

    # The samples up to one that has an entry, and that one, are a piece of the row.
    def piece(i):
        first = hl.if_else(i == 0, 0, hl.int32(ht.col[i - 1]) + 1)
        last = hl.if_else(i == count, SAMPLES - 1, hl.int32(ht.col[i]))
        places = hl.range(first, last + 1)
        return places.map(lambda c: hl.or_missing((i < count) & (c == last), entry(ht, i)))

    ht = ht.select(entries=hl.range(count + 1).flatmap(piece))
    cols = [hl.Struct(s=f"S{i:06}") for i in range(SAMPLES)]
    ht = ht.annotate_globals(cols=hl.literal(cols, "array<struct{s: str}>"))
    return ht._unlocalize_entries("entries", "cols", ["s"])


calls = matrix_table(
    "calls",
    lambda ht, i: hl.struct(
        LGT=hl.unphased_diploid_gt_index_call(hl.bit_rshift(ht.LGT[i], 3)),
        LA=ht.LA[i],
        GQ=ht.GQ[i],
        DP=ht.DP[i],
    ),
    ["locus", "alleles"],
)
blocks = matrix_table(
    "blocks",
    lambda ht, i: hl.struct(LEN=ht.end[i] - ht.locus.position, GQ=ht.GQ[i], DP=ht.DP[i]),
    ["locus"],
).annotate_rows(ref_allele="A")
hl.vds.VariantDataset(
    blocks.annotate_entries(END=blocks.locus.position + blocks.LEN - 1), calls
).write(f"{directory}/h2.vds", overwrite=True)

ht = hl.Table.from_spark(spark.read.parquet(f"{directory}/exons.parquet"))
start, end = (hl.locus("chr1", position, "GRCh38") for position in (ht.start, ht.end))
ht = ht.key_by(interval=hl.interval(start, end)).select()
ht.write(f"{directory}/exons.ht", overwrite=True)
vds = hl.vds.read_vds(f"{directory}/h2.vds")
print(vds.variant_data.count(), vds.reference_data.count(), vds.reference_data.n_partitions())
