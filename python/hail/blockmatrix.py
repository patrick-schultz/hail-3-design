"""Matrices with a value for each two columns of a matrix table."""

from __future__ import annotations

import itertools
from typing import TYPE_CHECKING

from . import _bridge
from .expr import Expression

if TYPE_CHECKING:
    from collections.abc import Iterator

    import numpy as np
    import pyarrow as pa


class BlockMatrix:
    """A matrix of float64. In Hail 2 it is stored in blocks, and here it is in memory so far."""

    def __init__(self, matrix: _bridge.BlockMatrix):
        self._matrix = matrix

    def to_numpy(self) -> np.ndarray:
        """The matrix as an array of two dimensions. This runs the pipeline."""
        import numpy as np

        tiles = [tile for batch in self._matrix.collect() for tile in _tiles(batch)]
        if len(tiles) == 1:
            return tiles[0][1]
        places = dict(tiles)
        last = max(places)
        heights = [places[i, 0].shape[0] for i in range(last[0] + 1)]
        widths = [places[0, j].shape[1] for j in range(last[1] + 1)]
        whole = np.empty((sum(heights), sum(widths)))
        top = [0, *itertools.accumulate(heights)]
        left = [0, *itertools.accumulate(widths)]
        for (i, j), tile in tiles:
            whole[top[i] : top[i + 1], left[j] : left[j + 1]] = tile
        return whole


def _tiles(batch: pa.RecordBatch) -> Iterator[tuple[tuple[int, int], np.ndarray]]:
    """The blocks of a matrix that some rows hold, with the place of each, and without a copy."""
    *places, tiles = batch.columns
    for row in range(batch.num_rows):
        lines = tiles.slice(row, 1).flatten()
        cells = lines.flatten().to_numpy(zero_copy_only=True)
        place = tuple(blocks[row].as_py() for blocks in places) or (0, 0)
        yield place, cells.reshape(len(lines), -1) if len(lines) else cells.reshape(0, 0)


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
