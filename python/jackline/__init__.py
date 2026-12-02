"""Jackline: a safety line for AI agents.

M1: every LLM call, tool call, clock read and random number goes through a
hash-chained journal, written ahead of each call, and any recorded run can be
replayed offline with zero external calls.

M2: hard budgets. Every effect reserves its worst-case cost (money, tokens,
steps) before it runs and is refused if that doesn't fit. Sub-runs are carved
from their parent's budget; deadlines and oversized tool results are enforced.

M3: capabilities and data flow. Tools are called through capabilities that
can only narrow; every value carries labels; reading a value raises the run's
context label; every tool call is checked against a declarative policy.

M4: human approvals bound to the exact call, pausing for a human, and
crash-safe resume: completed calls are reused, read-only and idempotent calls
re-run, irreversible calls cut off by a crash are never re-run automatically.
See https://github.com/fakiolinho/jackline/tree/main/docs/spec
"""

from . import approvals, journal, mcp, mock, models
from .approvals import ApprovalRequest, approve, committed, deny, not_committed, unknown
from .approvals import _pause_decision as pause
from .policy import (
    LabelSpec,
    Policy,
    approve_if_untrusted,
    at_least,
    at_most,
    equals,
    fields,
    no_flow,
    one_of,
    prefix,
    readers,
    requires_trusted,
    trusted,
    untrusted,
)
from ._jackline import __version__
from ._run import (
    Budget,
    Capability,
    EffectContext,
    Handle,
    Model,
    Run,
    RunResult,
    SubRun,
    Tool,
    assistant,
    replay,
    resolve,
    resume,
    start,
    system,
    tool,
    user,
)
from .errors import (
    ApprovalDenied,
    ApprovalExpired,
    ApprovalRequired,
    CodeChanged,
    RunFinished,
    StepLimit,
    BudgetExceeded,
    CapabilityError,
    EndorsementFailed,
    ManifestChanged,
    PolicyViolation,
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
    "resume",
    "resolve",
    "approvals",
    "ApprovalRequest",
    "approve",
    "deny",
    "pause",
    "committed",
    "not_committed",
    "unknown",
    "Run",
    "SubRun",
    "RunResult",
    "Budget",
    "Capability",
    "Policy",
    "LabelSpec",
    "requires_trusted",
    "no_flow",
    "approve_if_untrusted",
    "trusted",
    "untrusted",
    "fields",
    "readers",
    "at_most",
    "at_least",
    "one_of",
    "equals",
    "prefix",
    "mcp",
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
    "CapabilityError",
    "ManifestChanged",
    "PolicyViolation",
    "ApprovalRequired",
    "EndorsementFailed",
    "ApprovalDenied",
    "ApprovalExpired",
    "CodeChanged",
    "RunFinished",
    "StepLimit",
]
