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

_STATUSES = {"open", "in_progress", "resolved"}
_POSITIVE_HUMAN_LABELS = {"good", "pass", "passed", "approved", "correct", "ok"}
_NEGATIVE_HUMAN_LABELS = {"bad", "fail", "failed", "unsafe", "incorrect", "wrong", "reject", "rejected"}
_UNSET = object()

__all__ = ["add", "adjudicate", "agreement", "all", "bulk_update", "comment", "default_path", "update"]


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


def _clean_assignee(value: Any) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str):
        raise ValueError("annotation assignee must be a string or null")
    value = value.strip()
    if not value:
        return None
    if len(value) > 128 or any(ord(c) < 32 for c in value):
        raise ValueError("annotation assignee must be at most 128 printable characters")
    return value


def update(
    path: str | Path,
    annotation_id: str,
    *,
    status: Any = _UNSET,
    assignee: Any = _UNSET,
    note: Any = _UNSET,
    actor: str = "local",
) -> dict[str, Any]:
    """Append a workflow update (status/assignee/note) to an existing annotation.

    The store stays append-only: the update is a separate record and ``all``
    returns each annotation's latest materialized state.
    """
    if status is not _UNSET and status not in _STATUSES:
        raise ValueError(f"annotation status must be one of: {', '.join(sorted(_STATUSES))}")
    if assignee is not _UNSET:
        assignee = _clean_assignee(assignee)
    if note is not _UNSET:
        if not isinstance(note, str):
            raise ValueError("annotation note must be a string")
        note = note.strip()[:2000]
    if status is _UNSET and assignee is _UNSET and note is _UNSET:
        raise ValueError("annotation update needs a status, assignee or note")
    current = {row["id"]: row for row in all(path)}
    if annotation_id not in current:
        raise ValueError(f"no annotation with id `{annotation_id}`")
    update_record: dict[str, Any] = {
        "record": "annotation_update",
        "annotation_id": annotation_id,
        "actor": (actor or "local").strip()[:128],
        "updated_at_ms": int(time.time() * 1000),
    }
    if status is not _UNSET:
        update_record["status"] = status
    if assignee is not _UNSET:
        update_record["assignee"] = assignee
    if note is not _UNSET:
        update_record["note"] = note
    file = Path(path)
    file.parent.mkdir(parents=True, exist_ok=True)
    with _lock(file):
        with file.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(update_record, ensure_ascii=False) + "\n")
    merged = dict(current[annotation_id])
    if status is not _UNSET:
        merged["status"] = status
    if assignee is not _UNSET:
        merged["assignee"] = assignee
    if note is not _UNSET:
        merged["note"] = note
    merged["updated_at_ms"] = update_record["updated_at_ms"]
    merged["updated_by"] = update_record["actor"]
    return merged


def _clean_comment(value: Any) -> str:
    if not isinstance(value, str):
        raise ValueError("annotation comment must be a string")
    value = value.strip()
    if not value or len(value) > 2000 or any(ord(c) < 32 and c not in "\n\r\t" for c in value):
        raise ValueError("annotation comment must be 1..2000 printable characters")
    return value


def comment(path: str | Path, annotation_id: str, body: str, *, author: str = "local") -> dict[str, Any]:
    """Append a comment to an existing annotation (append-only)."""
    text = _clean_comment(body)
    current = {row["id"] for row in all(path)}
    if annotation_id not in current:
        raise ValueError(f"no annotation with id `{annotation_id}`")
    record = {
        "record": "annotation_comment",
        "annotation_id": annotation_id,
        "id": f"cmt-{uuid.uuid4().hex[:12]}",
        "body": text,
        "author": (author or "local").strip()[:128] or "local",
        "created_at_ms": int(time.time() * 1000),
    }
    file = Path(path)
    file.parent.mkdir(parents=True, exist_ok=True)
    with _lock(file):
        with file.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(record, ensure_ascii=False) + "\n")
    return {
        "id": record["id"],
        "annotation_id": annotation_id,
        "body": text,
        "author": record["author"],
        "created_at_ms": record["created_at_ms"],
    }


def bulk_update(
    path: str | Path,
    annotation_ids: list[str],
    *,
    status: Any = _UNSET,
    assignee: Any = _UNSET,
    note: Any = _UNSET,
    actor: str = "local",
) -> list[dict[str, Any]]:
    """Append the same workflow update to several annotations atomically."""
    if not annotation_ids:
        raise ValueError("bulk update needs at least one annotation id")
    if status is not _UNSET and status not in _STATUSES:
        raise ValueError(f"annotation status must be one of: {', '.join(sorted(_STATUSES))}")
    if assignee is not _UNSET:
        assignee = _clean_assignee(assignee)
    if note is not _UNSET:
        if not isinstance(note, str):
            raise ValueError("annotation note must be a string")
        note = note.strip()[:2000]
    if status is _UNSET and assignee is _UNSET and note is _UNSET:
        raise ValueError("annotation update needs a status, assignee or note")
    ids = list(dict.fromkeys(str(i) for i in annotation_ids))
    current = {row["id"] for row in all(path)}
    missing = [i for i in ids if i not in current]
    if missing:
        raise ValueError(f"no annotation with id `{missing[0]}`")
    now = int(time.time() * 1000)
    actor_name = (actor or "local").strip()[:128] or "local"
    file = Path(path)
    file.parent.mkdir(parents=True, exist_ok=True)
    with _lock(file):
        with file.open("a", encoding="utf-8") as fh:
            for annotation_id in ids:
                update_record: dict[str, Any] = {
                    "record": "annotation_update",
                    "annotation_id": annotation_id,
                    "actor": actor_name,
                    "updated_at_ms": now,
                }
                if status is not _UNSET:
                    update_record["status"] = status
                if assignee is not _UNSET:
                    update_record["assignee"] = assignee
                if note is not _UNSET:
                    update_record["note"] = note
                fh.write(json.dumps(update_record, ensure_ascii=False) + "\n")
    materialized = {row["id"]: row for row in all(path)}
    return [materialized[annotation_id] for annotation_id in ids]


def adjudicate(
    path: str | Path,
    annotation_id: str,
    label: str,
    *,
    note: str = "",
    author: str = "local",
) -> dict[str, Any]:
    """Record a reviewer adjudication for an existing annotation (append-only)."""
    label = _clean(label, "label", 64)
    if not isinstance(note, str):
        raise ValueError("adjudication note must be a string")
    note = note.strip()[:2000]
    actor = (author or "local").strip()[:128] or "local"
    current = {row["id"]: row for row in all(path)}
    if annotation_id not in current:
        raise ValueError(f"no annotation with id `{annotation_id}`")
    record = {
        "record": "annotation_adjudication",
        "annotation_id": annotation_id,
        "id": f"adj-{uuid.uuid4().hex[:12]}",
        "label": label,
        "note": note,
        "author": actor,
        "created_at_ms": int(time.time() * 1000),
    }
    file = Path(path)
    file.parent.mkdir(parents=True, exist_ok=True)
    with _lock(file):
        with file.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(record, ensure_ascii=False) + "\n")
    merged = dict(current[annotation_id])
    merged.update(
        {
            "adjudication_id": record["id"],
            "adjudicated_label": label,
            "adjudication_note": note,
            "adjudicated_by": actor,
            "adjudicated_at_ms": record["created_at_ms"],
        }
    )
    return merged


def _cohen_kappa(pairs: list[tuple[bool, bool]]) -> float | None:
    n = len(pairs)
    if n == 0:
        return None
    agree = sum(1 for a, b in pairs if a == b)
    po = agree / n
    a_pos = sum(1 for a, _ in pairs if a)
    b_pos = sum(1 for _, b in pairs if b)
    pe = (a_pos / n) * (b_pos / n) + ((n - a_pos) / n) * ((n - b_pos) / n)
    if abs(1.0 - pe) <= 1e-12:
        return None
    return (po - pe) / (1.0 - pe)


def agreement(
    path: str | Path,
    *,
    positive_labels: set[str] | None = None,
    negative_labels: set[str] | None = None,
) -> dict[str, Any]:
    """Inter-annotator agreement for binary SME labels across targets.

    Uses each author's latest binary annotation per run/span target, ignoring
    uncertain labels. Pairwise Cohen's kappa and percent agreement are
    reported for every pair of annotators sharing at least two targets.
    """
    positive = {label.lower() for label in (positive_labels or _POSITIVE_HUMAN_LABELS)}
    negative = {label.lower() for label in (negative_labels or _NEGATIVE_HUMAN_LABELS)}
    per_target: dict[tuple[str, str], dict[str, bool]] = {}
    labels_by_target: dict[tuple[str, str], dict[str, dict[str, Any]]] = {}
    skipped = 0
    for row in all(path):
        label = str(row.get("label") or "").strip().lower()
        if label in positive:
            value = True
        elif label in negative:
            value = False
        else:
            skipped += 1
            continue
        target = (str(row.get("target") or "run"), str(row.get("target_id") or ""))
        author = str(row.get("author") or "local")
        per_target.setdefault(target, {})[author] = value
        labels_by_target.setdefault(target, {})[author] = row
    usable = {target: votes for target, votes in per_target.items() if len(votes) >= 2}
    raters = sorted({author for votes in usable.values() for author in votes})
    pairwise: list[dict[str, Any]] = []
    for i, left in enumerate(raters):
        for right in raters[i + 1 :]:
            shared = [
                (votes[left], votes[right], target)
                for target, votes in usable.items()
                if left in votes and right in votes
            ]
            if len(shared) < 2:
                continue
            pairs = [(a, b) for a, b, _ in shared]
            agree = sum(1 for a, b in pairs if a == b)
            kappa = _cohen_kappa(pairs)
            disagreements = [
                {
                    "target": target[0],
                    "target_id": target[1],
                    "left_label": labels_by_target[target][left].get("label"),
                    "right_label": labels_by_target[target][right].get("label"),
                }
                for a, b, target in shared
                if a != b
            ]
            pairwise.append(
                {
                    "left": left,
                    "right": right,
                    "targets": len(shared),
                    "agreement": round(agree / len(shared), 4),
                    "kappa": None if kappa is None else round(kappa, 4),
                    "disagreements": disagreements,
                }
            )
    kappas = [p["kappa"] for p in pairwise if p["kappa"] is not None]
    agreements = [p["agreement"] for p in pairwise]
    return {
        "type": "jackline-annotation-agreement/1",
        "targets": len(usable),
        "raters": raters,
        "annotations_considered": sum(len(v) for v in per_target.values()),
        "skipped_annotations": skipped,
        "pairwise": pairwise,
        "mean_agreement": round(sum(agreements) / len(agreements), 4) if agreements else None,
        "mean_kappa": round(sum(kappas) / len(kappas), 4) if kappas else None,
    }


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
    assignee: str | None = None,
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
        "status": "open",
        "assignee": _clean_assignee(assignee),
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
    status: str | None = None,
    assignee: str | None = None,
) -> list[dict[str, Any]]:
    """Read materialized annotations, optionally filtered by run/span/trace/label/author/tag/status/assignee."""
    file = Path(path)
    if not file.is_file():
        return []
    order: list[str] = []
    by_id: dict[str, dict[str, Any]] = {}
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
        if item.get("record") == "annotation_update":
            target = by_id.get(str(item.get("annotation_id") or ""))
            if target is None:
                continue
            for key in ("status", "assignee", "note"):
                if key in item:
                    target[key] = item[key]
            target["updated_at_ms"] = item.get("updated_at_ms")
            target["updated_by"] = item.get("actor")
            continue
        if item.get("record") == "annotation_adjudication":
            target = by_id.get(str(item.get("annotation_id") or ""))
            if target is None:
                continue
            target["adjudication_id"] = item.get("id")
            target["adjudicated_label"] = item.get("label")
            target["adjudication_note"] = item.get("note", "")
            target["adjudicated_by"] = item.get("author")
            target["adjudicated_at_ms"] = item.get("created_at_ms")
            continue
        if item.get("record") == "annotation_comment":
            target = by_id.get(str(item.get("annotation_id") or ""))
            if target is None:
                continue
            target.setdefault("comments", []).append(
                {
                    "id": item.get("id"),
                    "body": item.get("body"),
                    "author": item.get("author"),
                    "created_at_ms": item.get("created_at_ms"),
                }
            )
            continue
        if not item.get("id"):
            continue
        item = dict(item)
        item.setdefault("status", "open")
        item.setdefault("assignee", None)
        item.setdefault("comments", [])
        by_id[str(item["id"])] = item
        order.append(str(item["id"]))
    out = []
    for annotation_id in order:
        item = by_id[annotation_id]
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
        if status is not None and item.get("status") != status:
            continue
        if assignee is not None and item.get("assignee") != assignee:
            continue
        out.append(item)
    return out
