"""Reading journals."""

from __future__ import annotations

from typing import Any

from . import _jackline
from ._run import _open

__all__ = ["memory", "entries", "runs"]


def memory() -> _jackline.Kernel:
    """An in-memory journal. Pass it as ``journal=`` to ``start`` and ``replay``."""
    return _jackline.Kernel.memory()


def entries(run_id: str, journal: Any = "jackline.db") -> list[dict[str, Any]]:
    """A run's journal entries, oldest first. Raises ``JournalTampered`` if the
    hash chain is broken."""
    return list(_open(journal).entries(run_id))


def runs(journal: Any = "jackline.db") -> list[str]:
    """IDs of all runs in a journal."""
    return list(_open(journal).list_runs())
