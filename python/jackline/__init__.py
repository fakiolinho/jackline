"""Jackline: a safety line for AI agents.

M1 (this version): every LLM call, tool call, clock read and random number
goes through a hash-chained journal, written ahead of each call, and any
recorded run can be replayed offline with zero external calls.

Budgets, capabilities, data-flow labels and approvals arrive in M2–M4.
See https://github.com/fakiolinho/jackline/tree/main/docs/spec
"""

from . import journal, mock, models
from ._jackline import __version__
from ._run import (
    EffectContext,
    Handle,
    Model,
    Run,
    RunResult,
    Tool,
    assistant,
    replay,
    start,
    system,
    tool,
    user,
)
from .errors import (
    Divergence,
    EffectFailed,
    HandleMisuse,
    JacklineError,
    JournalTampered,
    RunExists,
    RunNotFound,
)

__all__ = [
    "__version__",
    "start",
    "replay",
    "Run",
    "RunResult",
    "Handle",
    "Tool",
    "tool",
    "EffectContext",
    "Model",
    "models",
    "mock",
    "journal",
    "user",
    "assistant",
    "system",
    "JacklineError",
    "Divergence",
    "EffectFailed",
    "HandleMisuse",
    "JournalTampered",
    "RunExists",
    "RunNotFound",
]
