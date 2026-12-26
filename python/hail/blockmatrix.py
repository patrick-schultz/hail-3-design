"""Matrices with a value for each two columns of a matrix table."""

from __future__ import annotations

from typing import TYPE_CHECKING

from . import _bridge
from .expr import Expression

if TYPE_CHECKING:
    import numpy


class BlockMatrix:
    """A matrix of float64. In Hail 2 it is stored in blocks, and here it is one result so far."""

    def __init__(self, matrix: _bridge.BlockMatrix):
        self._matrix = matrix

    def to_numpy(self) -> numpy.ndarray:
        """The matrix as an array of two dimensions. This runs the pipeline."""
        [tile] = [batch.column(0) for batch in self._matrix.collect() if batch.num_rows]
        rows = tile.flatten()
        cells = rows.flatten().to_numpy(zero_copy_only=True)
        return cells.reshape(len(rows), -1) if len(rows) else cells.reshape(0, 0)


def genetic_relatedness_matrix(call_expr: Expression) -> BlockMatrix:
    """How related each two samples are, by a call for each entry of a matrix table.

    With `z` the number of alternate alleles of a call, less the mean of its row, over
    `sqrt(mean * (2 - mean))`, and 0 where there is no call, it is `sum(z[s] * z[t])` over the rows,
    divided by half of their number. Rows where all calls have only the reference, or none has it,
    are left out.
    """
    mt = call_expr._source
    if mt is None:
        raise _bridge.HailError("genetic_relatedness_matrix needs an entry field of a matrix table")
    return BlockMatrix(mt._mt.genetic_relatedness_matrix(call_expr._expr))
