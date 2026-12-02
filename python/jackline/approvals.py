"""Human approvals (spec G5) and in-doubt receipts (spec G8)."""

from __future__ import annotations

import inspect
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from typing import Any, Literal

__all__ = [
    "ApprovalRequest",
    "Decision",
    "Receipt",
    "always",
    "approve",
    "committed",
    "deny",
    "not_committed",
    "pause",
    "unknown",
]


@dataclass(frozen=True)
class ApprovalRequest:
    """What a human is asked to approve. ``summary`` is written by the kernel
    from the real call and its labels, never by the model (spec G5)."""

    id: str
    tool: str
    args: dict[str, Any]
    summary: str
    #: Each argument's label: whether it's trusted and where it came from.
    arg_labels: dict[str, Any] = field(default_factory=dict)
    #: The run's context label when the call was decided.
    call_label: dict[str, Any] = field(default_factory=dict)
    findings: list[dict[str, Any]] = field(default_factory=list)
    #: Binds the decision to these exact arguments and labels.
    digest: str = ""
    expires_at: float = 0.0

    @classmethod
    def _from_kernel(cls, r: dict[str, Any]) -> ApprovalRequest:
        return cls(
            id=r["approval_id"],
            tool=r["target"],
            args=r.get("args") or {},
            summary=r.get("summary", ""),
            arg_labels=r.get("arg_labels") or {},
            call_label=r.get("call_label") or {},
            findings=r.get("findings") or [],
            digest=r.get("digest", ""),
            expires_at=(r.get("expires_ms") or 0) / 1000,
        )


@dataclass(frozen=True)
class Decision:
    kind: Literal["approve", "deny", "pause"]
    by: str = ""
    reason: str = ""


def approve(by: str = "", reason: str = "") -> Decision:
    """Allow this one call. It is single-use: it covers only this exact call."""
    return Decision("approve", by, reason)


def deny(reason: str = "", by: str = "") -> Decision:
    """Refuse this call. The agent gets ``ApprovalDenied``."""
    return Decision("deny", by, reason)


def _pause_decision() -> Decision:
    return Decision("pause")


Approver = Callable[[ApprovalRequest], Decision | Awaitable[Decision]]


def pause() -> Approver:
    """An approver that pauses the run. ``jl.start`` returns with status
    ``"paused"`` and the pending requests; continue later with
    ``jl.resume(..., approvals={request.id: jl.approve(by=...)})``."""

    def approver(_req: ApprovalRequest) -> Decision:
        return _pause_decision()

    return approver


def always(decision: Decision) -> Approver:
    """An approver that always gives the same answer. For tests."""

    def approver(_req: ApprovalRequest) -> Decision:
        return decision

    return approver


async def _ask(approver: Approver, req: ApprovalRequest) -> Decision:
    d = approver(req)
    if inspect.isawaitable(d):
        d = await d
    if not isinstance(d, Decision):
        raise TypeError("an approver must return jl.approve(), jl.deny() or jl.pause()")
    return d


# ---------------------------------------------------------------- in-doubt receipts


@dataclass(frozen=True)
class Receipt:
    kind: Literal["committed", "not_committed", "unknown"]
    value: Any = None


def committed(value: Any = None) -> Receipt:
    """The call did happen; ``value`` is what it returned."""
    return Receipt("committed", value)


def not_committed() -> Receipt:
    """The call didn't happen. It may run again, with the same idempotency key."""
    return Receipt("not_committed")


def unknown() -> Receipt:
    """Can't tell. The run stops with status ``"in_doubt"`` for a person to settle."""
    return Receipt("unknown")
