"""Jackline exceptions."""

from __future__ import annotations

from typing import Any

from ._jackline import Divergence, JacklineError, JournalTampered, RunExists, RunNotFound

__all__ = [
    "JacklineError",
    "Divergence",
    "RunExists",
    "RunNotFound",
    "JournalTampered",
    "EffectFailed",
    "HandleMisuse",
    "Refused",
    "BudgetExceeded",
    "DeadlineExceeded",
    "NoPrice",
    "ContextTooLarge",
    "OversizedInput",
]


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


_BY_CODE = {
    "budget": BudgetExceeded,
    "deadline": DeadlineExceeded,
    "no_price": NoPrice,
    "context_too_large": ContextTooLarge,
    "oversized_input": OversizedInput,
}


def refused_error(refusal: dict[str, Any], identity: str | None = None) -> Refused:
    return _BY_CODE.get(refusal["code"], Refused)(refusal, identity)
