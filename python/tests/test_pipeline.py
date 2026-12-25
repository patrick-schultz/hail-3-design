"""Pipelines written as users write them, against the same thing computed with loops."""

import random

import pyarrow as pa
import pytest

import hail as hl

N_ROWS, N_COLS = 200, 30


def call(j, k):
    """An unphased diploid call, as Hail packs it."""
    return (k * (k + 1) // 2 + j) << 3 | 2 << 1


@pytest.fixture(scope="module")
def data():
    """Generated genotypes: a list of rows, and a list of columns."""
    rng = random.Random(0)
    cols = [{"s": f"S{i}", "pop": rng.choice(["EUR", "AFR", None])} for i in range(N_COLS)]
    rows = []
    for i in range(N_ROWS):
        called = rng.choice([0.5, 0.9, 1.0])
        some = [rng.random() < called for _ in cols]
        rows.append(
            {
                "position": i * 10,
                "AF": rng.choice([0.001, 0.02, 0.3, None]),
                "info": {"AC": rng.randrange(5), "names": ["a", "b"][: rng.randrange(3)]},
                "GT": [call(0, rng.randrange(2)) if x else None for x in some],
                "DP": [rng.randrange(60) if x else None for x in some],
            }
        )
    return rows, cols


@pytest.fixture(scope="module")
def path(data, tmp_path_factory):
    rows, cols = data
    ints = pa.list_(pa.int32())
    info = pa.struct([("AC", pa.int32()), ("names", pa.list_(pa.string()))])
    schema = pa.schema(
        [
            ("position", pa.int32()),
            ("AF", pa.float64()),
            ("info", info),
            ("GT", ints),
            ("DP", ints),
        ]
    )
    table = pa.Table.from_pylist(rows, schema=schema)
    path = tmp_path_factory.mktemp("a directory") / "a [b] c.mt"
    hl.write_matrix_table(
        path,
        pa.Table.from_batches(table.to_batches(max_chunksize=64)),
        pa.Table.from_pylist(cols),
        entries=["GT", "DP"],
        row_key=["position"],
        col_key=["s"],
        calls=["GT"],
    )
    assert len(list(path.glob("row/*.parquet"))) == 4
    return path


@pytest.fixture(params=[None, 2], ids=["one process", "workers"])
def mt(path, tmp_path, request):
    hl.stop()
    hl.init(workers=request.param, tmp_dir=tmp_path)
    yield hl.read_matrix_table(path)
    hl.stop()


def mean(values):
    values = [x for x in values if x is not None]
    return sum(values) / len(values) if values else None


def test_the_tracer(mt, data):
    mt = mt.filter_cols(mt.pop == "EUR")
    mt = mt.filter_rows(mt.AF > 0.01)
    mt = mt.annotate_rows(cr=hl.agg.fraction(hl.is_defined(mt.GT)))
    mt = mt.filter_rows(mt.cr > 0.95)
    mt = mt.annotate_cols(dp=hl.agg.mean(mt.DP))
    found_rows, found_cols = mt.rows().collect(), mt.cols().collect()

    rows, cols = data
    kept = [i for i, col in enumerate(cols) if col["pop"] == "EUR"]
    expected = []
    for row in rows:
        cr = sum(row["GT"][i] is not None for i in kept) / len(kept)
        if row["AF"] is not None and row["AF"] > 0.01 and cr > 0.95:
            expected.append({**row, "cr": cr})
    assert 0 < len(expected) < len(rows) and 0 < len(kept) < len(cols)
    fields = ["position", "AF", "info", "cr"]
    assert found_rows == [{name: row[name] for name in fields} for row in expected]
    assert list(found_rows[0]) == fields
    # The columns are sorted by their key, so S10 is before S2.
    in_order, kept = kept, sorted(kept, key=lambda i: cols[i]["s"])
    assert kept != in_order
    depths = [mean(row["DP"][i] for row in expected) for i in kept]
    assert [col.s for col in found_cols] == [cols[i]["s"] for i in kept]
    assert [col.dp for col in found_cols] == pytest.approx(depths)
    found_cols = mt.key_cols_by().cols().collect()
    assert [col.s for col in found_cols] == [cols[i]["s"] for i in in_order]


def test_a_statistic_before_and_after_a_filter_of_the_columns(mt, data):
    mt = mt.annotate_rows(cr=hl.agg.fraction(hl.is_defined(mt.GT)), dp=hl.agg.mean(mt.DP))
    mt = mt.annotate_entries(above=mt.DP - mt.dp)
    mt = mt.annotate_rows(most=hl.agg.count_where(mt.above > 0))
    mt = mt.filter_cols(mt.pop == "EUR")
    mt = mt.annotate_rows(
        cr_eur=hl.agg.fraction(hl.is_defined(mt.GT)),
        above_eur=hl.agg.mean(mt.above),
    )
    rows, cols = data
    kept = [i for i, col in enumerate(cols) if col["pop"] == "EUR"]
    for found, row in zip(mt.rows().collect(), rows, strict=True):
        dp = mean(row["DP"])
        above = [None if x is None else x - dp for x in row["DP"]]
        assert found.cr == sum(x is not None for x in row["GT"]) / len(cols)
        assert found.most == sum(x is not None and x > 0 for x in above)
        assert found.cr_eur == sum(row["GT"][i] is not None for i in kept) / len(kept)
        expected = mean(above[i] for i in kept)
        assert found.above_eur == pytest.approx(expected, nan_ok=True)


def test_functions_and_operators(mt, data):
    rows, _ = data
    mt = mt.annotate_entries(low=(mt.DP < 10) | hl.is_missing(mt.DP))
    mt = mt.annotate_rows(
        n_alt=hl.agg.sum(mt.GT.n_alt_alleles()),
        n_low=hl.agg.count_where(mt.low),
        high=hl.agg.filter(~mt.low, hl.agg.fraction(mt.DP >= 30)),
        scaled=1 - mt.info.AC / 4,
        first=hl.coalesce(mt.info["names"][0], "none"),
        size=hl.if_else(hl.len(mt.info.names) > 1, 0.5, 2),
    )
    for found, row in zip(mt.rows().collect(), rows, strict=True):
        depths = [x for x in row["DP"] if x is not None and x >= 10]
        names = row["info"]["names"]
        assert found.n_alt == sum(x == call(0, 1) for x in row["GT"])
        assert found.n_low == N_COLS - len(depths)
        assert found.high == pytest.approx(sum(x >= 30 for x in depths) / len(depths))
        assert found.scaled == 1 - row["info"]["AC"] / 4
        assert found.first == (names[0] if names else "none")
        assert found.size == (0.5 if len(names) > 1 else 2.0)
        assert found.info.AC == row["info"]["AC"]


def test_a_type_error_is_on_the_line_that_made_it(mt):
    with pytest.raises(hl.HailError, match=r"\+.*float64, str"):
        mt.AF + "x"
    with pytest.raises(hl.HailError, match="bool, not float64"):
        hl.agg.filter(mt.AF, hl.agg.count())
    with pytest.raises(hl.HailError, match="truth value"):
        _ = mt.AF > 0.1 and mt.AF < 0.2
    with pytest.raises(AttributeError, match="no field dp"):
        _ = mt.dp
    with pytest.raises(hl.HailError, match="outside an aggregation"):
        mt.filter_rows(mt.DP > 10)


def test_a_field_of_an_earlier_matrix_table_is_not_read_as_a_new_one(mt):
    changed = mt.annotate_rows(AF=1 - mt.AF)
    with pytest.raises(hl.HailError, match="before a method changed it"):
        changed.filter_rows(mt.AF > 0.5)


def test_what_is_not_built_is_an_error(mt, path):
    with pytest.raises(hl.NotBuiltError, match="column key"):
        mt.annotate_cols(x=0.5).key_cols_by("x").cols()
    with pytest.raises(hl.NotBuiltError):
        hl.agg.sum(hl.agg.mean(mt.DP))
    with pytest.raises(hl.NotBuiltError):
        hl.literal([1, 2])
    with pytest.raises(hl.HailError, match="no dataset"):
        hl.read_matrix_table(path / "row")
    with pytest.raises(hl.HailError, match="already"):
        empty = pa.table({"x": pa.array([], pa.int32())})
        hl.write_matrix_table(path, empty, empty, entries=[])
