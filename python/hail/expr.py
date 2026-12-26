"""Expressions: Python's operators, as calls of Hail's functions."""

from __future__ import annotations

from typing import TYPE_CHECKING, Any

from . import _bridge
from .struct import Row

if TYPE_CHECKING:
    from .matrixtable import MatrixTable

# A type is written as Hail prints it.
tbool = "bool"
tint32 = "int32"
tint64 = "int64"
tfloat32 = "float32"
tfloat64 = "float64"
tstr = "str"
tcall = "call"


class Expression:
    """A value for each row, column or entry, or for a group of entries. It has a type already."""

    __slots__ = ("_expr", "_source")

    # `==` makes an expression, so there is no hash that agrees with it.
    __hash__ = None  # type: ignore[assignment]

    def __init__(self, expr: _bridge.Expr, source: MatrixTable | None = None):
        self._expr = expr
        # The matrix table that a field of it was taken from.
        self._source = source

    @property
    def dtype(self) -> str:
        return self._expr.dtype

    def __repr__(self) -> str:
        return f"<Expression of type {self.dtype}>"

    def __bool__(self) -> bool:
        raise _bridge.HailError(
            "an expression has no truth value in Python: "
            "write &, | and ~ for and, or and not, and hl.if_else for if"
        )

    def __iter__(self):
        raise TypeError("an expression cannot be iterated over")

    def __eq__(self, other: Any) -> Expression:  # type: ignore[override]
        return apply("==", self, other)

    def __ne__(self, other: Any) -> Expression:  # type: ignore[override]
        return apply("!=", self, other)

    def __lt__(self, other: Any) -> Expression:
        return apply("<", self, other)

    def __le__(self, other: Any) -> Expression:
        return apply("<=", self, other)

    def __gt__(self, other: Any) -> Expression:
        return apply(">", self, other)

    def __ge__(self, other: Any) -> Expression:
        return apply(">=", self, other)

    def __add__(self, other: Any) -> Expression:
        return apply("+", self, other)

    def __radd__(self, other: Any) -> Expression:
        return apply("+", other, self)

    def __sub__(self, other: Any) -> Expression:
        return apply("-", self, other)

    def __rsub__(self, other: Any) -> Expression:
        return apply("-", other, self)

    def __mul__(self, other: Any) -> Expression:
        return apply("*", self, other)

    def __rmul__(self, other: Any) -> Expression:
        return apply("*", other, self)

    def __truediv__(self, other: Any) -> Expression:
        return apply("/", self, other)

    def __rtruediv__(self, other: Any) -> Expression:
        return apply("/", other, self)

    def __floordiv__(self, other: Any) -> Expression:
        return apply("//", self, other)

    def __rfloordiv__(self, other: Any) -> Expression:
        return apply("//", other, self)

    def __and__(self, other: Any) -> Expression:
        return apply("&", self, other)

    def __rand__(self, other: Any) -> Expression:
        return apply("&", other, self)

    def __or__(self, other: Any) -> Expression:
        return apply("|", self, other)

    def __ror__(self, other: Any) -> Expression:
        return apply("|", other, self)

    def __invert__(self) -> Expression:
        return apply("~", self)

    def __getitem__(self, item: Any) -> Expression:
        """A field of a struct, or an element of an array."""
        if isinstance(item, str):
            return Expression(self._expr.get_field(item), self._source)
        return apply("[]", self, item)

    def __getattr__(self, name: str) -> Expression:
        """A field of a struct."""
        if name.startswith("__"):
            raise AttributeError(name)
        try:
            return self[name]
        except _bridge.HailError as error:
            raise AttributeError(str(error)) from error

    def n_alt_alleles(self) -> Expression:
        """The number of alleles of a call that are not the reference."""
        return apply("n_alt_alleles", self)


def literal(value: Any) -> Expression:
    """A Python value as an expression. An expression is returned as it is."""
    if isinstance(value, Expression):
        return value
    return Expression(_bridge.Expr.literal(value))


def apply(function: str, *args: Any) -> Expression:
    args = [literal(arg) for arg in args]
    return _of(_bridge.Expr.apply(function, [arg._expr for arg in args]), args)


def _of(expr: _bridge.Expr, parts: list[Expression]) -> Expression:
    return Expression(expr, next((part._source for part in parts if part._source), None))


def missing(dtype: str) -> Expression:
    return Expression(_bridge.Expr.missing(dtype))


def is_defined(expression: Any) -> Expression:
    """Whether it is not missing, or for `table[key]`, whether the table has a row with the key."""
    if isinstance(expression, Row):
        return expression._is_defined
    return apply("is_defined", expression)


def is_missing(expression: Any) -> Expression:
    return ~is_defined(expression)


def coalesce(first: Any, *others: Any) -> Expression:
    """The first of these that is not missing."""
    if not others:
        return literal(first)
    return apply("coalesce", first, coalesce(*others))


def if_else(condition: Any, consequent: Any, alternate: Any) -> Expression:
    parts = [literal(part) for part in (condition, consequent, alternate)]
    return _of(_bridge.Expr.if_else(*(part._expr for part in parts)), parts)


def float64(x: Any) -> Expression:
    return apply("to_float64", x)


def int64(x: Any) -> Expression:
    return apply("to_int64", x)


def sqrt(x: Any) -> Expression:
    return apply("sqrt", float64(x))


def len(x: Any) -> Expression:
    """The number of elements of an array."""
    return apply("len", x)
