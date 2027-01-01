"""compare.py DIR: fail unless the plan, the loop and Hail 2 gave the same results."""

import sys

import numpy as np
import pyarrow.parquet as pq

RATIOS = {"r_ti_tv", "r_ti_tv_singleton", "r_het_hom_var", "r_insertion_deletion"}


def numbers(table, name):
    column = table[name].combine_chunks()
    assert column.null_count == 0, name
    while hasattr(column, "values"):
        column = column.flatten()
    return np.asarray(column)


def compare(method, sort, left_out):
    plan = pq.read_table(f"{sys.argv[1]}/plan-{method}.parquet")
    hail2 = pq.read_table(f"{sys.argv[1]}/hail2-{method}.parquet").sort_by(sort)
    names = [name for name in hail2.column_names if name not in left_out | {sort}]
    others = {"Hail 2": hail2}
    if method == "sample_qc":
        others["the loop"] = pq.read_table(f"{sys.argv[1]}/loop-{method}.parquet")
    for other, table in others.items():
        for name in names:
            a, b = numbers(plan, name), numbers(table, name)
            assert a.shape == b.shape and np.allclose(a, b, rtol=1e-12, atol=0), (other, name)
        total = sum(len(numbers(plan, name)) for name in names)
        print(f"{method}: {len(names)} outputs, {total} numbers equal to those of {other}")


def compare_dense_calls():
    plan = pq.read_table(f"{sys.argv[1]}/plan-dense_calls.parquet")
    hail2 = pq.read_table(f"{sys.argv[1]}/hail2-dense_calls.parquet").sort_by("locus")
    # Hail 2 has no row for a variant without calls.
    some = np.isin(numbers(plan, "locus"), numbers(hail2, "locus"))
    a, b = numbers(plan, "mean")[some], numbers(hail2, "mean")
    assert a.shape == b.shape and np.allclose(a, b, rtol=1e-12, atol=0)
    print(f"dense_calls: {len(b)} of {len(some)} rows equal to those of Hail 2")


compare("sample_qc", "s", RATIOS)
compare("interval_coverage", "start", set())
compare_dense_calls()
