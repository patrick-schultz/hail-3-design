"""Pipelines written as users write them, against the same thing computed with loops."""

import math
import random

import numpy as np
import pyarrow as pa
import pytest

import hail as hl
from hail import _bridge

N_ROWS, N_COLS = 200, 30
GENES = {"ABC": 0.5, "BCD": None, "CDE": 1.5}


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
                "gene": rng.choice([*GENES, "unknown", None]),
                "info": {"AC": rng.randrange(5), "names": ["a", "b"][: rng.randrange(3)]},
                "GT": [call(0, rng.randrange(2)) if x else None for x in some],
                "DP": [rng.randrange(60) if x else None for x in some],
            }
        )
    return rows, cols


@pytest.fixture(scope="module", params=_bridge.FORMATS)
def path(data, tmp_path_factory, request):
    rows, cols = data
    ints = pa.list_(pa.int32())
    info = pa.struct([("AC", pa.int32()), ("names", pa.list_(pa.string()))])
    schema = pa.schema(
        [
            ("position", pa.int32()),
            ("AF", pa.float64()),
            ("gene", pa.string()),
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
        format=request.param,
    )
    assert len(list(path.glob(f"row/*.{request.param}"))) == 4
    return path


@pytest.fixture(scope="module")
def tables(data, tmp_path_factory):
    """Tables with a key: genes by name, every third row by position, and columns by two fields."""
    rows, cols = data
    at = tmp_path_factory.mktemp("tables")
    genes = pa.table({"name": list(GENES), "score": pa.array(GENES.values(), pa.float64())})
    hl.write_table(at / "genes.ht", genes, key=["name"])
    third = [row["position"] for row in rows[::3]]
    places = pa.table({"at": pa.array(third, pa.int32()), "half": [x / 2 for x in third]})
    batches = places.to_batches(max_chunksize=20)
    hl.write_table(at / "places.ht", pa.Table.from_batches(batches), key=["at"])
    ages = sorted((col["pop"], col["s"], i) for i, col in enumerate(cols) if col["pop"])
    ages = pa.Table.from_pylist([{"pop": pop, "id": s, "age": i} for pop, s, i in ages])
    hl.write_table(at / "ages.ht", ages, key=["pop", "id"])
    return at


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
    fields = ["position", "AF", "gene", "info", "cr"]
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


def test_every_stage_can_be_read(mt):
    mt = mt.filter_rows(mt.AF > 0.01)
    mt = mt.annotate_cols(dp=hl.agg.mean(mt.DP))
    stages = mt.cols().explain()
    assert "filter(rows, AF > 0.01)" in stages.frames and "gene" in stages.frames
    # Nothing reads the other fields.
    assert "gene" not in stages.restricted and "GT" not in stages.restricted
    assert "[row][col]" in stages.scheduled and "[row][col]" not in stages.restricted
    # A later plan reads a materialized frame by the name that its own plan has here.
    assert "materialized_0:\n" in stages.logical and "TableScan: materialized_0\n" in stages.logical
    assert "\nresult:\n" in stages.logical
    assert stages.physical is None and "=== physical" not in str(stages)
    stages = mt.cols().explain(physical=True)
    assert stages.physical.count("AggregateExec: mode=Partial") == 1
    for stage in ["frames", "restricted", "scheduled", "logical", "physical"]:
        assert f"=== {stage}\n" in str(stages)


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


def test_fields_of_the_row_of_a_table(mt, data, tables):
    rows, cols = data
    genes = hl.read_table(tables / "genes.ht")
    places = hl.read_table(tables / "places.ht")
    ages = hl.read_table(tables / "ages.ht")
    mt = mt.annotate_rows(score=genes[mt.gene].score, half=places[mt.row_key]["half"])
    mt = mt.annotate_cols(age=ages[mt.pop, mt.s].age)
    mt = mt.annotate_cols(near=hl.agg.sum(hl.if_else(places[mt.position].half < 300, mt.DP, 0)))
    found_rows = mt.rows().collect()
    for i, (found, row) in enumerate(zip(found_rows, rows, strict=True)):
        assert found.score == GENES.get(row["gene"])
        assert found.half == (None if i % 3 else row["position"] / 2)
    assert {row.score for row in found_rows} == {0.5, 1.5, None}
    # `half` is missing for most rows, and what is not known to be less than 300 is not added.
    near = [row for row in rows[::3] if row["position"] / 2 < 300]
    for i, found in enumerate(mt.key_cols_by().cols().collect()):
        assert found.age == (i if cols[i]["pop"] else None)
        assert found.near == sum(row["DP"][i] or 0 for row in near)


def test_whether_a_table_has_a_row(mt, data, tables):
    rows, cols = data
    genes = hl.read_table(tables / "genes.ht")
    places = hl.read_table(tables / "places.ht")
    ages = hl.read_table(tables / "ages.ht")
    found = hl.is_defined(genes[mt.gene])
    scored = mt.annotate_rows(found=found, score=genes[mt.gene].score).rows().collect()
    # The table has the gene BCD, whose score is missing.
    assert [row.found for row in scored] == [row["gene"] in GENES for row in rows]
    assert any(row.found and row.score is None for row in scored)

    def positions(mt):
        return [row.position for row in mt.rows().collect()]

    every = [row["position"] for row in rows]
    is_third = hl.is_defined(places[mt.row_key])
    assert positions(mt.filter_rows(is_third)) == every[::3]
    others = [x for i, x in enumerate(every) if i % 3]
    assert positions(mt.filter_rows(is_third, keep=False)) == others
    assert positions(mt.filter_rows(hl.is_missing(places[mt.row_key]))) == others

    kept = mt.filter_cols(hl.is_defined(ages[mt.pop, mt.s]))
    kept = kept.annotate_cols(n=hl.agg.count_where(hl.is_defined(places[mt.position])))
    found_cols = kept.key_cols_by().cols().collect()
    assert [col.s for col in found_cols] == [col["s"] for col in cols if col["pop"]]
    assert {col.n for col in found_cols} == {len(rows[::3])}


def test_a_table_of_results(mt, data):
    rows, _ = data
    common = mt.filter_rows(mt.AF > 0.01)
    common = common.annotate_rows(dp=hl.agg.mean(common.DP)).rows()
    mt = mt.annotate_rows(common=common[mt.row_key].dp)
    for found, row in zip(mt.rows().collect(), rows, strict=True):
        is_common = row["AF"] is not None and row["AF"] > 0.01
        expected = mean(row["DP"]) if is_common else None
        assert found.common == (expected and pytest.approx(expected))


def test_groups_of_rows(mt, data):
    rows, cols = data
    mt = mt.annotate_cols(all=hl.agg.sum(mt.DP))
    by_gene = mt.group_rows_by(mt.gene).aggregate(
        dp=hl.agg.sum(mt.DP), share=hl.agg.sum(mt.DP) / mt.all
    )
    by_gene = by_gene.annotate_rows(most=hl.agg.count_where(by_gene.dp > 900))
    assert list(by_gene.row_key) == ["gene"] and list(by_gene.col_key) == ["s"]
    in_order = [*sorted([*GENES, "unknown"]), None]
    members = [[row for row in rows if row["gene"] == gene] for gene in in_order]
    depths = [[sum(r["DP"][i] or 0 for r in some) for i in range(N_COLS)] for some in members]
    most = [sum(x > 900 for x in row) for row in depths]
    assert 0 < sum(most) < len(in_order) * N_COLS
    assert by_gene.rows().collect() == [
        {"gene": gene, "most": n} for gene, n in zip(in_order, most, strict=True)
    ]
    shares = by_gene.annotate_cols(one=hl.agg.sum(by_gene.share)).cols().collect()
    assert [col.one for col in shares] == pytest.approx([1.0] * len(cols))


def test_what_rows_are_grouped_by(mt, data):
    rows, _ = data
    n = {"n": hl.agg.count()}

    def keys(grouped):
        return [list(row.values()) for row in grouped.aggregate(**n).rows().collect()]

    def distinct(key):
        return [list(key) for key in sorted({key(row) for row in rows})]

    by_count = mt.group_rows_by(mt.info.AC, "position")
    assert keys(by_count) == distinct(lambda row: (row["info"]["AC"], row["position"]))
    by_part = mt.group_rows_by(part=mt.position // 100)
    assert keys(by_part) == distinct(lambda row: (row["position"] // 100,))
    with pytest.raises(hl.HailError, match="needs a name"):
        mt.group_rows_by(mt.position // 100)
    with pytest.raises(hl.HailError, match="field of the entries"):
        mt.group_rows_by(mt.DP)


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
    with pytest.raises(hl.HailError, match="a matrix table at .*, not a table"):
        hl.read_table(path)
    with pytest.raises(hl.HailError, match="already"):
        empty = pa.table({"x": pa.array([], pa.int32())})
        hl.write_matrix_table(path, empty, empty, entries=[])
    with pytest.raises(hl.HailError, match="no format called csv"):
        hl.write_table(path / "x.ht", empty, format="csv")


def test_a_table_with_nothing_but_a_key(mt, tmp_path):
    hl.write_table(tmp_path / "names.ht", pa.table({"name": ["ABC"]}), key=["name"])
    names = hl.read_table(tmp_path / "names.ht")
    assert list(names[mt.gene]) == []
    found = mt.filter_rows(hl.is_defined(names[mt.gene])).rows().collect()
    assert {row.gene for row in found} == {"ABC"}
    with pytest.raises(hl.HailError, match="cannot be looked up in a key of"):
        names[mt.position]


def test_a_lookup_that_is_not_built_is_an_error(mt, tables):
    genes = hl.read_table(tables / "genes.ht")
    with pytest.raises(hl.HailError, match=r"\(int32\) cannot be looked up in a key of \(str\)"):
        genes[mt.position]
    with pytest.raises(AttributeError, match="no field name"):
        _ = genes[mt.gene].name  # the key, which is not in the row, as in Hail 2
    with pytest.raises(hl.NotBuiltError, match="Row"):
        mt.annotate_rows(gene_info=genes[mt.gene])
    with pytest.raises(hl.HailError, match="key"):
        hl.write_table(tables / "unkeyed.ht", pa.table({"x": [1]}))
        hl.read_table(tables / "unkeyed.ht")[mt.position]
    with pytest.raises(hl.NotBuiltError, match="field of a table"):
        genes["score"]
    with pytest.raises(hl.HailError, match="a table at .*, not a matrix table"):
        hl.read_matrix_table(tables / "genes.ht")
    with pytest.raises(hl.HailError, match="not sorted by its key"):
        backwards = pa.table({"x": [2, 1]})
        hl.write_table(tables / "backwards.ht", backwards, key=["x"])


def test_relatedness_of_some_samples(path, data):
    rows, cols = data
    mt = hl.read_matrix_table(path)
    mt = mt.filter_cols(mt.pop == "EUR")
    kept = [j for j, col in enumerate(cols) if col["pop"] == "EUR"]
    deep = hl.if_else(mt.DP > 10, mt.GT, hl.missing(hl.tcall))
    n_alt = {call(0, 0): 0.0, call(0, 1): 1.0}
    x = np.array(
        [[n_alt[r["GT"][j]] if (r["DP"][j] or 0) > 10 else np.nan for j in kept] for r in rows]
    )
    total, called = np.nansum(x, axis=1), (~np.isnan(x)).sum(axis=1)
    x = x[(total > 0) & (total < 2 * called)]
    mean = np.nanmean(x, axis=1, keepdims=True)
    z = np.nan_to_num((x - mean) / np.sqrt(mean * (2 - mean)))
    found = hl.genetic_relatedness_matrix(deep).to_numpy()
    assert 0 < len(z) < len(rows) and found.shape == (len(kept), len(kept))
    np.testing.assert_allclose(found, z.T @ z / (len(z) / 2), rtol=1e-12, atol=1e-12)


def test_relatedness_of_no_samples(path):
    mt = hl.read_matrix_table(path).filter_cols(False)
    assert hl.genetic_relatedness_matrix(mt.GT).to_numpy().shape == (0, 0)


def test_the_input_of_a_large_product_is_stored_in_the_directory_that_was_given(path, tmp_path):
    hl.stop()
    hl.init(tmp_dir=tmp_path / "given", task_memory=1)
    matrix = hl.genetic_relatedness_matrix(hl.read_matrix_table(path).GT)
    whole = matrix.to_numpy()
    (tmp_path / "given").chmod(0o500)
    with pytest.raises(hl.HailError, match="given"):
        matrix.to_numpy()
    (tmp_path / "given").chmod(0o700)
    assert len(whole) and not list((tmp_path / "given").iterdir())
    hl.stop()


@pytest.mark.parametrize("workers", [None, 2])
def test_a_matrix_that_is_too_large_for_a_task_is_computed_in_blocks(workers, tmp_path):
    """Two blocks of samples, and more than one strip of rows, with the default sizes."""
    samples, sites = 4100, 600
    rng = np.random.default_rng(0)
    calls = np.array([call(0, 0), call(0, 1), call(1, 1)], "i4")[
        rng.integers(0, 3, (sites, samples))
    ]
    offsets = np.arange(sites + 1, dtype="i4") * samples
    calls = pa.ListArray.from_arrays(
        offsets, pa.array(calls.ravel(), mask=rng.random(calls.size) < 0.1)
    )
    hl.write_matrix_table(
        tmp_path / "wide.mt",
        pa.table({"i": np.arange(sites, dtype="i4"), "GT": calls}),
        pa.table({"s": np.arange(samples, dtype="i4")}),
        entries=["GT"],
        row_key=["i"],
        col_key=["s"],
        calls=["GT"],
    )

    def relatedness(**limits):
        hl.stop()
        hl.init(tmp_dir=tmp_path / "tmp", **limits)
        mt = hl.read_matrix_table(tmp_path / "wide.mt")
        return hl.genetic_relatedness_matrix(mt.GT).to_numpy()

    whole = relatedness()
    blocks = relatedness(workers=workers, task_memory=samples * samples * 8 - 1)
    assert blocks.shape == (samples, samples)
    np.testing.assert_allclose(blocks, whole, rtol=1e-9, atol=1e-9)
    assert not [path for path in (tmp_path / "tmp").rglob("*") if path.is_file()]
    mt = hl.read_matrix_table(tmp_path / "wide.mt")
    with pytest.raises(hl.HailError, match="there are no rows to multiply"):
        hl.genetic_relatedness_matrix(mt.filter_rows(False).GT).to_numpy()
    hl.stop()


def test_relatedness_needs_a_call_of_each_entry(path):
    mt = hl.read_matrix_table(path)
    with pytest.raises(hl.HailError, match="needs an entry field"):
        hl.genetic_relatedness_matrix(hl.missing(hl.tcall))
    with pytest.raises(hl.HailError):
        hl.genetic_relatedness_matrix(mt.DP)


def test_sqrt(path):
    mt = hl.read_matrix_table(path)
    rows = mt.annotate_rows(x=hl.sqrt(mt.position), y=hl.sqrt(-1)).rows().collect()
    assert [row.x for row in rows] == [math.sqrt(row.position) for row in rows]
    assert all(math.isnan(row.y) for row in rows)
