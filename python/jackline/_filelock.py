"""Cross-platform advisory lock for local JSONL/JSON stores.

POSIX uses ``fcntl.flock``; Windows falls back to ``msvcrt.locking`` on the
first byte. On platforms/runtimes without either, locking is a no-op (single
writer assumptions), matching the existing behaviour on Windows.
"""

from __future__ import annotations

import contextlib
import time
from collections.abc import Iterator
from pathlib import Path

__all__ = ["file_lock"]


@contextlib.contextmanager
def file_lock(lock_path: str | Path) -> Iterator[None]:
    path = Path(lock_path)
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        import fcntl
    except ImportError:
        fcntl = None  # type: ignore[assignment]
    try:
        import msvcrt
    except ImportError:
        msvcrt = None  # type: ignore[assignment]
    with path.open("a+b") as fh:
        locked = False
        if fcntl is not None:
            fcntl.flock(fh.fileno(), fcntl.LOCK_EX)
            locked = True
        elif msvcrt is not None:
            fh.seek(0)
            if fh.read(1) == b"":
                fh.write(b"\0")
                fh.flush()
            while True:
                try:
                    fh.seek(0)
                    msvcrt.locking(fh.fileno(), msvcrt.LK_LOCK, 1)
                    locked = True
                    break
                except OSError:
                    time.sleep(0.05)
        try:
            yield
        finally:
            if locked and fcntl is not None:
                fcntl.flock(fh.fileno(), fcntl.LOCK_UN)
            elif locked and msvcrt is not None:
                try:
                    fh.seek(0)
                    msvcrt.locking(fh.fileno(), msvcrt.LK_UNLCK, 1)
                except OSError:
                    pass
