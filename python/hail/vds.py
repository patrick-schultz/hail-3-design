"""Variant datasets, which store calls sparsely and reference data as blocks along the genome."""

from __future__ import annotations

import os
from collections.abc import Sequence
from typing import Any

from . import _bridge
from .matrixtable import MatrixTable


class VariantDataset:
    """The calls of some samples, and the blocks where each of them has only the reference."""

    def __init__(self, vds: _bridge.VariantDataset):
        self._vds = vds


def read_vds(path: str | os.PathLike[str]) -> VariantDataset:
    return VariantDataset(_bridge.read_vds(os.fspath(path)))


def to_dense_mt(vds: VariantDataset) -> MatrixTable:
    """A matrix table with the entry fields of the calls.

    An entry is the call of the sample at the row, or else the reference block that covers the
    locus. If there is neither, there is no entry, so an aggregation does not count it.
    """
    return MatrixTable(vds._vds.to_dense_mt())


def write_vds(
    path: str | os.PathLike[str],
    rows: Any,
    cols: Any,
    variant_data: Any,
    reference_data: Any,
    *,
    contig: tuple[str, int],
    row_key: Sequence[str],
    col_key: Sequence[str] = (),
    calls: Sequence[str] = (),
    format: str = "parquet",
) -> None:
    """Write Arrow tables as a VDS on one contig, given by its name and length. This stands in for
    an import.

    `rows` is sorted by `row_key`, whose first field is an int32 position. Each batch of it becomes
    a strip, which starts at its first position. `variant_data` has a row for each call, with the
    numbers of its `row` and `col`, and `reference_data` one for each block, with its `col` and the
    positions from `start` up to `end`, and not that one. The columns named in `calls` hold calls,
    as Hail 2 packs them into an int32. `format` is "parquet", or "vortex" if Hail was built with
    it.
    """
    tables = rows, cols, variant_data, reference_data
    keys = list(row_key), list(col_key)
    _bridge.write_vds(os.fspath(path), *tables, contig, *keys, list(calls), format)
