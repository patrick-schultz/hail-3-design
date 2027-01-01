"""Hail 3, as far as the prototype goes.

A thin caller of the Rust module `hail2`, which decides what every method means. What is not built
yet raises `NotBuiltError`.
"""

from . import agg, vds
from ._bridge import HailError, NotBuiltError
from .blockmatrix import BlockMatrix, genetic_relatedness_matrix
from .context import init, stop
from .expr import (
    Expression,
    coalesce,
    float64,
    if_else,
    int64,
    is_defined,
    is_missing,
    len,
    literal,
    missing,
    sqrt,
    tbool,
    tcall,
    tfloat32,
    tfloat64,
    tint32,
    tint64,
    tstr,
)
from .matrixtable import (
    Explanation,
    GroupedMatrixTable,
    MatrixTable,
    Table,
    read_matrix_table,
    read_table,
    write_matrix_table,
    write_table,
)
from .struct import Struct

__all__ = [
    "BlockMatrix",
    "Explanation",
    "Expression",
    "GroupedMatrixTable",
    "HailError",
    "MatrixTable",
    "NotBuiltError",
    "Struct",
    "Table",
    "agg",
    "coalesce",
    "float64",
    "genetic_relatedness_matrix",
    "if_else",
    "init",
    "int64",
    "is_defined",
    "is_missing",
    "len",
    "literal",
    "missing",
    "read_matrix_table",
    "read_table",
    "sqrt",
    "stop",
    "tbool",
    "tcall",
    "tfloat32",
    "tfloat64",
    "tint32",
    "tint64",
    "tstr",
    "vds",
    "write_matrix_table",
    "write_table",
]
