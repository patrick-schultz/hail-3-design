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

    The workers exchange files in `tmp_dir`, which a pipeline deletes when it ends.

    Every task of a matrix product holds a whole result. One of more than `task_memory` bytes is an
    error. The default is 512 MB, which is 8,192 samples.
    """
    # The same Python, so the workers have the same build of Hail.
    command = [sys.executable, "-m", "hail.worker"]
    _bridge.start(workers, command, os.fspath(tmp_dir or tempfile.gettempdir()), task_memory)


def stop() -> None:
    """End the workers, so that `init` can be called again."""
    _bridge.stop()
