"""Matrix tables and tables. Nothing runs before a method that returns values."""

from __future__ import annotations

import os
from collections.abc import Callable, Sequence
from dataclasses import dataclass, fields
from typing import Any

from . import _bridge
from .expr import Expression, literal
from .struct import Row, Struct, of_arrow


class MatrixTable:
    """Row fields, column fields, and entry fields with a value for each row and column."""

    def __init__(self, mt: _bridge.MatrixTable):
        self._mt = mt

    def __getitem__(self, name: str) -> Expression:
        return Expression(self._mt.field(name), self)

    def __getattr__(self, name: str) -> Expression:
        if name.startswith("_"):
            raise AttributeError(name)
        try:
            return self[name]
        except _bridge.HailError as error:
            raise AttributeError(str(error)) from error

    @property
    def row_key(self) -> Struct:
        """The fields that the rows are sorted by."""
        return Struct(**{name: self[name] for name in self._mt.row_key})

    @property
    def col_key(self) -> Struct:
        return Struct(**{name: self[name] for name in self._mt.col_key})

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

    def group_rows_by(self, *exprs: str | Expression, **named_exprs: Any) -> GroupedMatrixTable:
        """Put rows with equal values of these in a group, whose row key they become.

        A row field, or its name, keeps its name. Any other expression needs one: `x=mt.a + 1`.
        """
        key = []
        for expr in exprs:
            field = self[expr] if isinstance(expr, str) else expr
            name = field._expr.name if isinstance(field, Expression) else None
            if name is None:
                raise _bridge.HailError("group_rows_by needs a name for an expression, as in x=...")
            key.append((name, field._expr))
        return GroupedMatrixTable(self._mt.group_rows_by(key + _fields(named_exprs)))

    def rows(self) -> Table:
        return Table(self._mt.rows())

    def cols(self) -> Table:
        """The column fields. A column key would sort them, which is not built yet."""
        return Table(self._mt.cols())


def _annotate(method: Callable[..., _bridge.MatrixTable], fields: dict[str, Any]) -> MatrixTable:
    return MatrixTable(method(_fields(fields)))


def _fields(fields: dict[str, Any]) -> list[tuple[str, _bridge.Expr]]:
    return [(name, literal(value)._expr) for name, value in fields.items()]


class GroupedMatrixTable:
    """A matrix table whose rows are in groups, from `MatrixTable.group_rows_by`."""

    def __init__(self, grouped: _bridge.GroupedMatrixTable):
        self._grouped = grouped

    def aggregate(self, **fields: Any) -> MatrixTable:
        """A row for each group, sorted by the key, with these entry fields.

        An aggregation is over the entries that a column has in the rows of a group.
        """
        return _annotate(self._grouped.aggregate, fields)


class Table:
    """Rows, in order."""

    def __init__(self, table: _bridge.Table):
        self._table = table

    def index(self, *exprs: Any) -> Row:
        """The fields of the row with this key, for each row or column that the key is a field of.

        They are missing where there is no such row, which `hl.is_defined` tells. The key is not one
        of them. It is given as an expression for each field of the key of this table, or a struct
        of them, as `mt.row_key` is.
        """
        if len(exprs) == 1 and isinstance(exprs[0], Struct):
            exprs = tuple(exprs[0].values())
        is_defined, fields = self._table.index([literal(expr)._expr for expr in exprs])
        return Row(Expression(is_defined), {name: Expression(value) for name, value in fields})

    def __getitem__(self, key: Any) -> Row:
        """`table[a, b]` is `table.index(a, b)`."""
        if isinstance(key, str):
            raise _bridge.NotBuiltError("a field of a table, as an expression, is not built yet")
        return self.index(*key) if isinstance(key, tuple) else self.index(key)

    def collect(self) -> list[Struct]:
        """Every row. This runs the pipeline."""
        return [of_arrow(row) for batch in self._table.collect() for row in batch.to_pylist()]

    def explain(self, physical: bool = False) -> Explanation:
        """How `collect` would run: the frames of this pipeline, and what each pass makes of them.

        With `physical`, also the plans that DataFusion runs. To know them it has to compute every
        frame that is materialized, which can take as long as `collect`.
        """
        return Explanation(*self._table.explain(physical))


@dataclass(frozen=True, repr=False)
class Explanation:
    """Every stage of a query, as text."""

    frames: str
    """What the methods of Hail 2 became."""
    restricted: str
    """The same, without what nothing reads, and with filters moved toward the reads."""
    scheduled: str
    """The same, with the layouts and the tasks."""
    logical: str
    """A DataFusion plan for each materialized frame, and one for the result."""
    physical: str | None
    """The plans that DataFusion runs, if they were asked for."""

    def __str__(self) -> str:
        stages = ((field.name, getattr(self, field.name)) for field in fields(self))
        return "\n\n".join(f"=== {name}\n{text.strip()}" for name, text in stages if text)

    __repr__ = __str__


def read_matrix_table(path: str | os.PathLike[str]) -> MatrixTable:
    return MatrixTable(_bridge.read_matrix_table(os.fspath(path)))


def read_table(path: str | os.PathLike[str]) -> Table:
    return Table(_bridge.read_table(os.fspath(path)))


def write_table(
    path: str | os.PathLike[str],
    rows: Any,
    *,
    key: Sequence[str] = (),
    calls: Sequence[str] = (),
    format: str = "parquet",
) -> None:
    """Write an Arrow table, sorted by `key`, as a table. This stands in for an import.

    The columns named in `calls` hold calls, as Hail 2 packs them into an int32. Each batch becomes
    a file. `format` is "parquet", or "vortex" if Hail was built with it.
    """
    _bridge.write_table(os.fspath(path), rows, list(key), list(calls), format)


def write_matrix_table(
    path: str | os.PathLike[str],
    rows: Any,
    cols: Any,
    *,
    entries: Sequence[str],
    row_key: Sequence[str] = (),
    col_key: Sequence[str] = (),
    calls: Sequence[str] = (),
    format: str = "parquet",
) -> None:
    """Write Arrow tables as a matrix table. This stands in for an import.

    `rows` has a row for each row of the matrix, sorted by `row_key`. The columns named in `entries`
    are the entry fields: each value is a list with an element for each row of `cols`. The columns
    named in `calls` hold calls, as Hail 2 packs them into an int32. Each batch becomes a file.
    `format` is "parquet", or "vortex" if Hail was built with it.
    """
    _bridge.write_matrix_table(
        os.fspath(path),
        rows,
        cols,
        list(entries),
        list(row_key),
        list(col_key),
        list(calls),
        format,
    )
