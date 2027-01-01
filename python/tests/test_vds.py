"""Dense calls from a VDS, against what Hail 2 makes of the same one."""

import json
from pathlib import Path

import numpy as np
import pyarrow as pa
import pytest

import hail as hl
from hail import _bridge

FIXTURES = Path(__file__).parents[2] / "crates" / "core" / "fixtures"
I32, I64 = pa.int32(), pa.int64()
ROWS = pa.schema({"locus": I32, "alt": pa.string(), "group": pa.string()})
CALLS = pa.schema({"row": I64, "col": I64, "LGT": I32, "DP": I32, "GQ": I32, "PID": pa.string()})
BLOCKS = pa.schema({"col": I64, "start": I32, "end": I32, "DP": I32, "GQ": I32, "MIN_DP": I32})


@pytest.fixture(scope="module")
def hail2():
    """A generated VDS, and results of Hail 2 on it, which `generate_vds.py` writes."""
    return json.loads((FIXTURES / "to_dense_mt.json").read_text())


def tables(hail2, starts=(0,)):
    """The arguments of `write_vds`, with a strip from each of these rows."""
    rows = pa.Table.from_pylist(hail2["rows"], schema=ROWS)
    cols = range(hail2["n_cols"])
    ends = [*starts[1:], len(rows)]
    strips = [rows.slice(start, end - start) for start, end in zip(starts, ends, strict=True)]
    blocks = [{**block, "end": block["start"] + block["length"]} for block in hail2["blocks"]]
    return {
        "rows": pa.concat_tables(strips),
        "cols": pa.table({"s": [f"s{i:02}" for i in cols], "i": pa.array(cols, I32)}),
        "variant_data": pa.Table.from_pylist(hail2["calls"], schema=CALLS),
        "reference_data": pa.Table.from_pylist(blocks, schema=BLOCKS),
        "contig": ("chr1", hail2["length"]),
        "row_key": ["locus", "alt"],
        "col_key": ["s"],
        "calls": ["LGT"],
    }


@pytest.fixture(scope="module", params=_bridge.FORMATS)
def path(hail2, tmp_path_factory, request):
    path = tmp_path_factory.mktemp("data") / "small.vds"
    # Rows 4 and 5 have the same locus.
    hl.vds.write_vds(path, **tables(hail2, starts=[0, 4, 20, 45]), format=request.param)
    for directory in ["row", "calls", "reference"]:
        assert len(list(path.glob(f"{directory}/*.{request.param}"))) == 4
    return path


@pytest.fixture(params=[None, 2], ids=["one process", "workers"])
def mt(path, tmp_path, request):
    hl.stop()
    hl.init(workers=request.param, tmp_dir=tmp_path)
    yield hl.vds.to_dense_mt(hl.vds.read_vds(path))
    hl.stop()


def statistics(mt):
    return {
        "n": hl.agg.count(),
        "called": hl.agg.count_where(hl.is_defined(mt.LGT)),
        "deep": hl.agg.filter(mt.DP > 20, hl.agg.count()),
        "dp": hl.agg.sum(mt.DP),
    }


def values(table, names):
    return [[row[name] for name in names] for row in table.collect()]


def test_statistics_of_the_entries(mt, hail2):
    names = list(statistics(mt))
    assert values(mt.annotate_rows(**statistics(mt)).rows(), names) == hail2["by_row"]
    assert values(mt.annotate_cols(**statistics(mt)).cols(), names) == hail2["by_col"]


def test_the_call_rate_counts_only_entries(mt, hail2):
    mt = mt.annotate_rows(cr=hl.agg.fraction(hl.is_defined(mt.LGT)))
    rates = [called / n if n else None for n, called, *_ in hail2["by_row"]]
    assert 1.0 in rates and min(rates) < 1
    # Some samples have neither a call nor a block somewhere.
    assert {n for n, *_ in hail2["by_row"]} > {hail2["n_cols"]}
    assert [row.cr for row in mt.rows().collect()] == rates

    kept = mt.filter_rows(mt.cr > 0.9).filter_cols(mt.i < 6)
    kept = kept.annotate_rows(n_alt=hl.agg.sum(kept.LGT.n_alt_alleles()))
    expected = []
    for rate, row, entries in zip(rates, hail2["rows"], hail2["entries"], strict=True):
        if rate > 0.9:
            calls = [entry[0] for entry in entries[:6] if entry]
            n_alt = sum({4: 0, 12: 1, 20: 2}[call] for call in calls if call)
            expected.append({**row, "cr": rate, "n_alt": n_alt})
    assert 0 < len(expected) < len(rates)
    assert kept.rows().collect() == expected


def test_groups_of_dense_calls(mt, hail2):
    grouped = mt.group_rows_by(mt.group).aggregate(n=hl.agg.count())
    grouped = grouped.annotate_rows(cells=hl.agg.count(), total=hl.agg.sum(grouped.n))
    assert values(grouped.rows(), ["group", "cells", "total"]) == hail2["by_group"]


def test_a_path_can_go_up(path, hail2):
    mt = hl.vds.to_dense_mt(hl.vds.read_vds(path / "calls" / ".."))
    names = list(statistics(mt))
    assert values(mt.annotate_rows(**statistics(mt)).rows(), names) == hail2["by_row"]


def test_what_is_not_there_is_an_error(path, hail2, tmp_path):
    with pytest.raises(hl.HailError, match="a VDS at .*, not a matrix table"):
        hl.read_matrix_table(path)
    with pytest.raises(hl.HailError, match="a VDS at .*, not a table"):
        hl.read_table(path)
    hl.write_table(tmp_path / "x.ht", pa.table({"x": [1]}))
    with pytest.raises(hl.HailError, match="a table at .*, not a VDS"):
        hl.vds.read_vds(tmp_path / "x.ht")


def test_a_vds_that_does_not_fit_is_not_written(hail2, tmp_path):
    whole = tables(hail2)
    calls, blocks = whole["variant_data"], whole["reference_data"]
    after = {"contig": ("chr1", 100)}
    far = blocks.set_column(0, "col", pa.array([99] * len(blocks), I64))
    lost = calls.set_column(0, "row", pa.array([None] * len(calls), I64))
    renamed = blocks.rename_columns(["col", "start", "stop", "DP", "GQ", "MIN_DP"])
    cases = [
        (tables(hail2, starts=[0, 5]), "row 4 is not in the strip"),
        (whole | {"variant_data": pa.concat_tables([calls, calls])}, "has two of them at"),
        (whole | {"variant_data": lost}, "row is not a coordinate on each row"),
        (whole | {"reference_data": far}, "no column 99"),
        (whole | {"reference_data": renamed}, "reference have no column end"),
        (whole | after, "not a stretch of the contig"),
        (whole | {"row_key": []}, "need a key"),
        (whole | {"row_key": ["alt"]}, "not sorted|int32"),
    ]
    for arguments, why in cases:
        with pytest.raises(hl.HailError, match=why):
            hl.vds.write_vds(tmp_path / "bad.vds", **arguments)
        with pytest.raises(hl.HailError, match="no dataset"):
            hl.vds.read_vds(tmp_path / "bad.vds")


def test_a_vds_with_nothing_in_it(hail2, tmp_path):
    arguments = tables(hail2)
    for name in ["rows", "variant_data", "reference_data"]:
        arguments[name] = arguments[name].slice(0, 0)
    hl.vds.write_vds(tmp_path / "empty.vds", **arguments)
    mt = hl.vds.to_dense_mt(hl.vds.read_vds(tmp_path / "empty.vds"))
    assert mt.annotate_rows(n=hl.agg.count()).rows().collect() == []
    counts = mt.annotate_cols(n=hl.agg.count()).cols().collect()
    assert [col.n for col in counts] == [0] * hail2["n_cols"]


def test_relatedness(mt, hail2):
    found = hl.genetic_relatedness_matrix(mt.LGT).to_numpy()
    np.testing.assert_allclose(found, hail2["relatedness"], rtol=1e-12, atol=1e-12)
