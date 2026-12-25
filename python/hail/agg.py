"""Aggregators, for use in `annotate_rows`, `annotate_cols`, `filter_rows` and `filter_cols`."""

from __future__ import annotations

from typing import Any

from . import _bridge
from .expr import Expression, float64, if_else, literal, missing, tfloat64


def _aggregate(aggregator: str, *args: Any) -> Expression:
    return Expression(_bridge.Expr.aggregate(aggregator, [literal(arg)._expr for arg in args]))


def count() -> Expression:
    return _aggregate("count")


def sum(expr: Any) -> Expression:
    return _aggregate("sum", expr)


def mean(expr: Any) -> Expression:
    return _aggregate("mean", expr)


def filter(condition: Any, aggregation: Expression) -> Expression:
    """The aggregation over the elements where the condition is true."""
    return Expression(aggregation._expr.filter(literal(condition)._expr))


def count_where(condition: Any) -> Expression:
    return filter(condition, count())


def fraction(predicate: Any) -> Expression:
    """The fraction of elements where the predicate is true, or missing if there is no element."""
    n = count()
    return if_else(n == 0, missing(tfloat64), float64(count_where(predicate)) / n)
