"""Local human annotations for runs and trace spans.

Annotations are append-only JSONL records kept next to the journal by default
(``<journal>.annotations.jsonl``). They are quality feedback, separate from
Jackline's safety approvals and endorsements, and can be filtered to build eval
datasets.
"""

from __future__ import annotations

import contextlib
import json
import os
import time
import uuid
from collections.abc import Iterator
from pathlib import Path
from typing import Any

__all__ = ["add", "all", "default_path"]


def default_path(journal: str | Path | None = None) -> Path:
    if journal is not None:
        return Path(str(journal) + ".annotations.jsonl")
    return Path.cwd() / ".jackline" / "annotations.jsonl"


@contextlib.contextmanager
def _lock(path: Path) -> Iterator[None]:
    path.parent.mkdir(parents=True, exist_ok=True)
    lock_path = path.with_suffix(path.suffix + ".lock")
    try:
        import fcntl
    except ImportError:
        yield
        return
    with lock_path.open("a+", encoding="utf-8") as fh:
        fcntl.flock(fh.fileno(), fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(fh.fileno(), fcntl.LOCK_UN)


def _clean(value: Any, name: str, max_len: int) -> str:
    if not isinstance(value, str):
        raise ValueError(f"annotation {name} must be a string")
    value = value.strip()
    if not value or len(value) > max_len or any(ord(c) < 32 for c in value):
        raise ValueError(f"annotation {name} must be 1..{max_len} printable characters")
    return value


def add(
    path: str | Path,
    *,
    target: str,
    target_id: str,
    label: str,
    note: str = "",
    author: str = "local",
    run_id: str | None = None,
    span_id: str | None = None,
    trace_id: str | None = None,
    tags: list[str] | None = None,
) -> dict[str, Any]:
    """Create and persist one annotation record."""
    if target not in ("run", "span"):
        raise ValueError("annotation target must be 'run' or 'span'")
    record = {
        "id": f"ann-{uuid.uuid4().hex[:12]}",
        "target": target,
        "target_id": _clean(target_id, "target_id", 256),
        "label": _clean(label, "label", 64),
        "note": (note or "").strip()[:2000],
        "author": (author or "local").strip()[:128],
        "run_id": (run_id or (target_id if target == "run" else None)),
        "span_id": span_id or (target_id if target == "span" else None),
        "trace_id": trace_id,
        "tags": [str(t)[:64] for t in (tags or []) if str(t).strip()],
        "created_at_ms": int(time.time() * 1000),
        "pid": os.getpid(),
    }
    file = Path(path)
    file.parent.mkdir(parents=True, exist_ok=True)
    with _lock(file):
        with file.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(record, ensure_ascii=False) + "\n")
    return record


def all(
    path: str | Path,
    *,
    run_id: str | None = None,
    span_id: str | None = None,
    trace_id: str | None = None,
    label: str | None = None,
    author: str | None = None,
    tag: str | None = None,
) -> list[dict[str, Any]]:
    """Read annotations, optionally filtered by run/span/trace/label/author/tag."""
    file = Path(path)
    if not file.is_file():
        return []
    out = []
    for line in file.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            item = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(item, dict):
            continue
        if run_id is not None and item.get("run_id") != run_id:
            continue
        if span_id is not None and item.get("span_id") != span_id:
            continue
        if trace_id is not None and item.get("trace_id") != trace_id:
            continue
        if label is not None and item.get("label") != label:
            continue
        if author is not None and item.get("author") != author:
            continue
        if tag is not None and tag not in (item.get("tags") or []):
            continue
        out.append(item)
    return out
