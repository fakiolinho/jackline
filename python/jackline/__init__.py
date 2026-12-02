"""Jackline: a safety line for AI agents.

M1: every LLM call, tool call, clock read and random number goes through a
hash-chained journal, written ahead of each call, and any recorded run can be
replayed offline with zero external calls.

M2: hard budgets. Every effect reserves its worst-case cost (money, tokens,
steps) before it runs and is refused if that doesn't fit. Sub-runs are carved
from their parent's budget; deadlines and oversized tool results are enforced.

Capabilities, data-flow labels and approvals arrive in M3–M4.
See https://github.com/fakiolinho/jackline/tree/main/docs/spec
"""

from . import journal, mock, models
from ._jackline import __version__
from ._run import (
    Budget,
    EffectContext,
    Handle,
    Model,
    Run,
    RunResult,
    SubRun,
    Tool,
    assistant,
    replay,
    start,
    system,
    tool,
    user,
)
from .errors import (
    BudgetExceeded,
    ContextTooLarge,
    DeadlineExceeded,
    Divergence,
    EffectFailed,
    HandleMisuse,
    JacklineError,
    JournalTampered,
    NoPrice,
    OversizedInput,
    Refused,
    RunExists,
    RunNotFound,
)

__all__ = [
    "__version__",
    "start",
    "replay",
    "Run",
    "SubRun",
    "RunResult",
    "Budget",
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
    "Refused",
    "BudgetExceeded",
    "DeadlineExceeded",
    "NoPrice",
    "ContextTooLarge",
    "OversizedInput",
]
