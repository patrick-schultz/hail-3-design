"""Workers that are processes of their own, and what happens when they die."""

import os
import shutil
import signal
import subprocess
import sys
import threading
import time

import pyarrow as pa
import pytest

import hail as hl

N_FILES, N_ROWS = 4, 10


@pytest.fixture(scope="module")
def path(tmp_path_factory):
    """Four files, each with a row field of 40 MB, which a task takes a while to write."""
    path = tmp_path_factory.mktemp("data") / "wide.mt"
    n = N_FILES * N_ROWS
    rows = pa.table(
        {
            "i": pa.array(range(n), pa.int32()),
            "text": [str(i % 10) * 4_000_000 for i in range(n)],
            "x": pa.array([[i, 2 * i, None] for i in range(n)], pa.list_(pa.int32())),
        }
    )
    batches = pa.Table.from_batches(rows.combine_chunks().to_batches(max_chunksize=N_ROWS))
    cols = pa.table({"s": ["a", "b", "c"]})
    hl.write_matrix_table(path, batches, cols, entries=["x"], row_key=["i"], col_key=["s"])
    return path


@pytest.fixture
def scratch(tmp_path):
    """Hail with two workers, and the directory where they exchange files."""
    hl.stop()
    hl.init(workers=2, tmp_dir=tmp_path)
    yield tmp_path
    hl.stop()
    wait_until(lambda: not workers_of(os.getpid()))


def workers_of(pid):
    found = subprocess.run(["pgrep", "-P", str(pid), "-f", "hail.worker"], capture_output=True)
    return {int(pid) for pid in found.stdout.split()}


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def wait_until(done):
    end = time.monotonic() + 10
    while not done():
        assert time.monotonic() < end
        time.sleep(0.01)


def signal_all(pids, which):
    for pid in pids:
        os.kill(pid, which)


def sums(path):
    mt = hl.read_matrix_table(path)
    return mt.annotate_cols(n=hl.agg.sum(mt.x)).cols()


SUMS = [{"s": "a", "n": 780}, {"s": "b", "n": 1560}, {"s": "c", "n": 0}]


def test_workers_give_the_same_and_are_kept(path, scratch):
    table = sums(path)
    assert table.collect() == SUMS
    first = workers_of(os.getpid())
    assert len(first) == 2
    assert table.collect() == SUMS
    assert workers_of(os.getpid()) == first
    assert not any(scratch.iterdir())


def test_workers_killed_within_a_task(path, scratch):
    """They are killed while the files they write are not complete, and others run their tasks."""
    assert sums(path).collect() == SUMS
    rows = hl.read_matrix_table(path).rows()
    for _ in range(20):
        found = []
        run = threading.Thread(target=lambda found=found: found.append(rows.collect()))
        workers = workers_of(os.getpid())
        run.start()
        half_written = []
        while run.is_alive() and not half_written:
            # The local store writes to a name with a `#`, and renames the complete file.
            half_written = list(scratch.glob("*/*/*.arrow#*"))
        signal_all(workers, signal.SIGSTOP)
        within = any(file.exists() for file in half_written)
        signal_all(workers, signal.SIGKILL)
        run.join()
        [found] = found
        assert [row.i for row in found] == list(range(N_FILES * N_ROWS))
        assert all(row.text == str(row.i % 10) * 4_000_000 for row in found)
        assert not any(scratch.iterdir())
        if within:
            assert workers.isdisjoint(workers_of(os.getpid()))
            return
    pytest.fail("no worker was killed within a task")


def test_a_worker_cannot_start(path, scratch, monkeypatch):
    hl.stop()
    monkeypatch.setattr(sys, "executable", "/no/such/python")
    hl.init(workers=2, tmp_dir=scratch)
    with pytest.raises(hl.HailError, match="cannot start a worker, /no/such/python"):
        sums(path).collect()


def test_an_error_in_a_worker_is_raised_here(path, scratch, tmp_path_factory):
    damaged = tmp_path_factory.mktemp("data") / "damaged.mt"
    shutil.copytree(path, damaged)
    file = sorted(damaged.glob("row/*.parquet"))[1]
    size = file.stat().st_size
    # The footer is left as it is, so planning finds nothing wrong.
    with file.open("r+b") as data:
        data.seek(4)
        data.write(b"\xff" * (size // 2))
    rows = hl.read_matrix_table(damaged).rows()
    with pytest.raises(hl.HailError) as with_workers:
        rows.collect()
    assert "lost" not in str(with_workers.value)
    assert not any(scratch.iterdir())
    hl.stop()
    with pytest.raises(hl.HailError) as alone:
        rows.collect()
    assert str(alone.value) in str(with_workers.value)


def test_init_is_once(scratch):
    with pytest.raises(hl.HailError, match="already started"):
        hl.init()
    hl.stop()
    with pytest.raises(hl.HailError, match="has to be a worker"):
        hl.init(workers=0)


DRIVER = """
import signal, sys, hail as hl
# A program started in the background of a shell ignores interrupts.
signal.signal(signal.SIGINT, signal.default_int_handler)
hl.init(workers=2, tmp_dir=sys.argv[2])
rows = hl.read_matrix_table(sys.argv[1]).rows()
print("started", flush=True)
while True:
    try:
        rows.collect()
    except KeyboardInterrupt:
        print("interrupted", flush=True)
"""


def test_workers_end_with_their_driver(path, tmp_path):
    command = [sys.executable, "-c", DRIVER, path, tmp_path]
    pipe = subprocess.PIPE
    driver = subprocess.Popen(command, stdout=pipe, stderr=pipe, text=True, start_new_session=True)
    try:
        assert driver.stdout.readline() == "started\n"
        wait_until(lambda: len(workers_of(driver.pid)) == 2)
        workers = workers_of(driver.pid)
        # They keep the tasks they have, or get next, so an interrupt gives up on both.
        signal_all(workers, signal.SIGSTOP)
        time.sleep(1)
        # As a terminal does, to every process of its group.
        os.killpg(driver.pid, signal.SIGINT)
        assert driver.stdout.readline() == "interrupted\n"
        wait_until(lambda: not any(map(alive, workers)))
        wait_until(lambda: len(workers_of(driver.pid)) == 2)
        workers = workers_of(driver.pid)
        os.killpg(driver.pid, signal.SIGINT)
        assert driver.stdout.readline() == "interrupted\n"
    finally:
        driver.kill()
        driver.wait()
    wait_until(lambda: not any(map(alive, workers)))
    # Workers do not see the interrupt, which is what a Python process would write about.
    assert driver.stderr.read() == ""
