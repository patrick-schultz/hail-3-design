"""The pipelines, the same text for Hail 2 and Hail 3.

`data` has a matrix table `mt`, a small table `genes` and a large one `sites`.
"""


def call_rate(hl, data):
    mt = data.mt
    return mt.annotate_rows(x=hl.agg.fraction(hl.is_defined(mt.GT))).rows()


def mean_depth(hl, data):
    mt = data.mt
    return mt.annotate_cols(x=hl.agg.mean(mt.DP)).cols()


def filtered_depth(hl, data):
    mt = data.mt
    mt = mt.filter_rows(hl.agg.fraction(hl.is_defined(mt.GT)) > 0.95)
    return mt.annotate_cols(x=hl.agg.mean(mt.DP)).cols()


def gene_carriers(hl, data):
    """The share of the samples that have a variant in each gene."""
    mt = data.mt
    n = hl.agg.count_where(mt.GT.n_alt_alleles() > 0)
    genes = mt.group_rows_by(mt.gene).aggregate(n=n)
    return genes.annotate_rows(x=hl.agg.fraction(genes.n > 0)).rows()


def small_lookup(hl, data):
    mt = data.mt
    mt = mt.filter_rows(data.genes[mt.gene].score > 0.5)
    return mt.annotate_cols(x=hl.agg.mean(mt.DP)).cols()


def small_lookup_in_a_dict(hl, data):
    """What `small_lookup` gives, without the shuffle that a table costs Hail 2."""
    mt = data.mt
    scores = hl.literal({row.name: row.score for row in data.genes.collect()})
    mt = mt.filter_rows(scores.get(mt.gene) > 0.5)
    return mt.annotate_cols(x=hl.agg.mean(mt.DP)).cols()


def large_lookup(hl, data):
    mt = data.mt
    mt = mt.filter_rows(data.sites[mt.position].score > 0.5)
    return mt.annotate_cols(x=hl.agg.mean(mt.DP)).cols()


ALL = [call_rate, mean_depth, filtered_depth, gene_carriers, small_lookup, large_lookup]
HAIL_2_ONLY = [small_lookup_in_a_dict]
