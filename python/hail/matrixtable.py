"""Matrix tables and tables. Nothing runs before a method that returns values."""

from __future__ import annotations

import os
from collections.abc import Callable, Sequence
from typing import Any

from . import _bridge
from .expr import Expression, literal
from .struct import Struct, of_arrow


class MatrixTable:
    """Row fields, column fields, and entry fields with a value for each row and column."""

    def __init__(self, mt: _bridge.MatrixTable):
        self._mt = mt

    def __getitem__(self, name: str) -> Expression:
        return Expression(self._mt.field(name))

    def __getattr__(self, name: str) -> Expression:
        if name.startswith("_"):
            raise AttributeError(name)
        try:
            return self[name]
        except _bridge.HailError as error:
            raise AttributeError(str(error)) from error

    def annotate_rows(self, **fields: Any) -> MatrixTable:
        """New row fields. An aggregation is over the entries of the row."""
        return _annotate(self._mt.annotate_rows, fields)

    def annotate_cols(self, **fields: Any) -> MatrixTable:
        """New column fields. An aggregation is over the entries of the column."""
        return _annotate(self._mt.annotate_cols, fields)

    def annotate_entries(self, **fields: Any) -> MatrixTable:
        return _annotate(self._mt.annotate_entries, fields)

    def filter_rows(self, expr: Any, keep: bool = True) -> MatrixTable:
        """The rows where `expr` is true, or with `keep=False` those where it is false."""
        return MatrixTable(self._mt.filter_rows(literal(expr)._expr, keep))

    def filter_cols(self, expr: Any, keep: bool = True) -> MatrixTable:
        return MatrixTable(self._mt.filter_cols(literal(expr)._expr, keep))

    def key_cols_by(self, *key: str) -> MatrixTable:
        return MatrixTable(self._mt.key_cols_by(list(key)))

    def rows(self) -> Table:
        return Table(self._mt.rows())

    def cols(self) -> Table:
        """The column fields. A column key would sort them, which is not built yet."""
        return Table(self._mt.cols())


def _annotate(method: Callable[..., _bridge.MatrixTable], fields: dict[str, Any]) -> MatrixTable:
    return MatrixTable(method([(name, literal(value)._expr) for name, value in fields.items()]))


class Table:
    """Rows, in order."""

    def __init__(self, table: _bridge.Table):
        self._table = table

    def collect(self) -> list[Struct]:
        """Every row. This runs the pipeline."""
        return [of_arrow(row) for batch in self._table.collect() for row in batch.to_pylist()]


def read_matrix_table(path: str | os.PathLike[str]) -> MatrixTable:
    return MatrixTable(_bridge.read_matrix_table(os.fspath(path)))


def write_matrix_table(
    path: str | os.PathLike[str],
    rows: Any,
    cols: Any,
    *,
    entries: Sequence[str],
    row_key: Sequence[str] = (),
    col_key: Sequence[str] = (),
    calls: Sequence[str] = (),
) -> None:
    """Write Arrow tables as a matrix table. This stands in for an import.

    `rows` has a row for each row of the matrix, sorted by `row_key`. The columns named in `entries`
    are the entry fields: each value is a list with an element for each row of `cols`. The columns
    named in `calls` hold calls, as Hail 2 packs them into an int32. Each batch becomes a file.
    """
    _bridge.write_matrix_table(
        os.fspath(path), rows, cols, list(entries), list(row_key), list(col_key), list(calls)
    )
