"""The pipelines, the same text for Hail 2 and Hail 3."""


def call_rate(hl, mt):
    return mt.annotate_rows(x=hl.agg.fraction(hl.is_defined(mt.GT))).rows()


def mean_depth(hl, mt):
    return mt.annotate_cols(x=hl.agg.mean(mt.DP)).cols()


def filtered_depth(hl, mt):
    mt = mt.filter_rows(hl.agg.fraction(hl.is_defined(mt.GT)) > 0.95)
    return mt.annotate_cols(x=hl.agg.mean(mt.DP)).cols()


ALL = [call_rate, mean_depth, filtered_depth]
