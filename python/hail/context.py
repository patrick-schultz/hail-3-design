"""Starting and stopping. Without `init`, everything runs in this process."""

from __future__ import annotations

import os
import sys
import tempfile

from . import _bridge


def init(
    workers: int | None = None,
    tmp_dir: str | os.PathLike[str] | None = None,
    task_memory: int | None = None,
) -> None:
    """Start Hail. With `workers`, pipelines run as tasks of that many processes on this machine.

    The workers exchange files in `tmp_dir`, and a large matrix product stores its input there, also
    without workers. A pipeline deletes them when it ends.

    A process that computes a matrix product holds a whole result, and at times a few. One of more
    than `task_memory` bytes is computed in blocks. The default is 4 GB, which is 23,170 samples.
    """
    # The same Python, so the workers have the same build of Hail.
    command = [sys.executable, "-m", "hail.worker"]
    _bridge.start(workers, command, os.fspath(tmp_dir or tempfile.gettempdir()), task_memory)


def stop() -> None:
    """End the workers, so that `init` can be called again."""
    _bridge.stop()
