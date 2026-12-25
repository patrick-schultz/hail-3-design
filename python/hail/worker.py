"""A worker, which `hail.init` starts as `python -m hail.worker`.

It reads tasks from its standard input, a line for each, and writes a line for each answer.
"""

import os
import queue
import threading

from . import _bridge


def main() -> None:
    # Only answers go to the driver. Whatever else is printed goes where errors go.
    answers = open(os.dup(1), "w", encoding="utf-8")
    os.dup2(2, 1)
    # Without a buffer, whose lock a thread would hold while Python ends.
    tasks = open(os.dup(0), "rb", buffering=0)
    waiting: queue.SimpleQueue[str] = queue.SimpleQueue()

    def read() -> None:
        for line in tasks:
            waiting.put(line.decode())
        # The driver is gone, so nobody waits for the task that may still be running.
        os._exit(0)

    threading.Thread(target=read, daemon=True).start()
    while True:
        print(_bridge.answer(waiting.get()), file=answers, flush=True)


if __name__ == "__main__":
    main()
