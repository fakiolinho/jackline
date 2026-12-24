"""Jackline exceptions."""

from __future__ import annotations

from typing import Any

from . import _jackline
from ._jackline import CodeChanged, Divergence, JacklineError, JournalTampered, RunExists, RunFinished, RunNotFound

__all__ = [
    "ApprovalDenied",
    "ApprovalExpired",
    "ApprovalRequired",
    "BudgetExceeded",
    "CapabilityError",
    "CodeChanged",
    "ContextTooLarge",
    "DeadlineExceeded",
    "Divergence",
    "EffectFailed",
    "EndorsementFailed",
    "HandleMisuse",
    "JacklineError",
    "JournalTampered",
    "ManifestChanged",
    "NoPrice",
    "OversizedInput",
    "PolicyViolation",
    "Refused",
    "RunExists",
    "RunFinished",
    "RunNotFound",
    "StepLimit",
    "UnmediatedCall",
    "UnmediatedCallWarning",
]


class UnmediatedCall(JacklineError):
    """Strict mode refused a direct network call from host code.

    Raised when ``jl.strict("refuse")`` is active and code outside a
    Jackline-mediated effect (``run.llm``, ``run.call``, an approver, or a
    reconciler) opens a network socket. Call the service through a tool or a
    model adapter instead.
    """


class UnmediatedCallWarning(UserWarning):
    """Strict warn mode saw a direct network call from host code."""


class EffectFailed(JacklineError):
    """An LLM call or tool failed.

    Raised the same way live and in replay, so agent code that handles a
    failure behaves identically when the run is replayed. In a live run the
    original exception is available as ``__cause__``.
    """

    def __init__(self, error_type: str, message: str, identity: str):
        super().__init__(f"{error_type} at {identity}: {message}")
        self.error_type = error_type
        self.message = message
        self.identity = identity


class StepLimit(JacklineError):
    """``run.agent()`` reached ``max_steps`` while the model was still calling tools."""


class HandleMisuse(JacklineError, TypeError):
    """A handle was used as if it were a plain value. Use ``run.reveal(handle)``."""


class Refused(JacklineError):
    """The kernel refused an effect before it ran. Nothing was sent or charged.

    Refusals are journaled, and a replay refuses at the same point in the same way.
    """

    def __init__(self, refusal: dict[str, Any], identity: str | None = None):
        super().__init__(refusal["message"])
        self.code: str = refusal["code"]
        self.message: str = refusal["message"]
        self.dimension: str | None = refusal.get("dimension")
        self.needed: int | None = refusal.get("needed")
        self.available: int | None = refusal.get("available")
        self.findings: list[dict[str, Any]] = refusal.get("findings") or []
        #: What to tell a model about this refusal: fixed text, never the arguments.
        self.model_message: str = refusal.get("model_message") or _jackline.model_message(self.code)
        self.identity = identity


class BudgetExceeded(Refused):
    """The effect's worst-case cost doesn't fit in what's left of the budget."""


class DeadlineExceeded(BudgetExceeded):
    """The run's wall-clock deadline has passed, or a call ran past it."""


class NoPrice(Refused):
    """A money budget is set, but no price is known for the model. Pass ``prices=``."""


class ContextTooLarge(BudgetExceeded):
    """The call's input may exceed the per-call ``context_tokens`` limit."""


class OversizedInput(Refused):
    """A tool result larger than ``max_tool_result_tokens`` was passed to a model."""


class CapabilityError(Refused):
    """The tool wasn't granted, or the call is outside what its capability allows."""


class ManifestChanged(CapabilityError):
    """A pinned tool (for example from an MCP server) changed its name, description or schema."""


class PolicyViolation(Refused):
    """The policy refused the call. ``explain()`` says which rule and why."""

    def explain(self) -> str:
        lines = [self.message]
        if self.findings:
            lines.append("")
            lines.append("To allow it: trust the data first (run.endorse with a check), get the value from a trusted")
            lines.append("tool instead, or change the rule (for example otherwise='approve').")
        return "\n".join(lines)


class ApprovalRequired(PolicyViolation):
    """The policy (or ``cap.requiring_approval()``) wants a human to approve
    this call, and the run has no ``approver``. Pass one to ``jl.start`` or
    ``jl.resume``."""


class ApprovalDenied(Refused):
    """A human said no to this call."""


class ApprovalExpired(Refused):
    """Nobody decided before the approval request expired."""


class EndorsementFailed(Refused):
    """``run.endorse`` was refused: the check wasn't trusted, or didn't return True."""


_BY_CODE = {
    "budget": BudgetExceeded,
    "deadline": DeadlineExceeded,
    "no_price": NoPrice,
    "context_too_large": ContextTooLarge,
    "oversized_input": OversizedInput,
    "capability": CapabilityError,
    "manifest_changed": ManifestChanged,
    "policy": PolicyViolation,
    "approval_required": ApprovalRequired,
    "endorsement_failed": EndorsementFailed,
    "approval_denied": ApprovalDenied,
    "approval_expired": ApprovalExpired,
}


def refused_error(refusal: dict[str, Any], identity: str | None = None) -> Refused:
    return _BY_CODE.get(refusal["code"], Refused)(refusal, identity)
