"""Jackline exceptions."""

from ._jackline import Divergence, JacklineError, JournalTampered, RunExists, RunNotFound

__all__ = [
    "JacklineError",
    "Divergence",
    "RunExists",
    "RunNotFound",
    "JournalTampered",
    "EffectFailed",
    "HandleMisuse",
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
