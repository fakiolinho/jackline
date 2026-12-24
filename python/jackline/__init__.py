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

from . import annotations, approvals, evals, journal, mcp, mock, models, playground, poppy, simulate, telemetry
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
from .approvals import ApprovalRequest, approve, committed, deny, not_committed, unknown
from .approvals import _pause_decision as pause
from .errors import (
    ApprovalDenied,
    ApprovalExpired,
    ApprovalRequired,
    BudgetExceeded,
    CapabilityError,
    CodeChanged,
    ContextTooLarge,
    DeadlineExceeded,
    Divergence,
    EffectFailed,
    EndorsementFailed,
    HandleMisuse,
    JacklineError,
    JournalTampered,
    ManifestChanged,
    NoPrice,
    OversizedInput,
    PolicyViolation,
    Refused,
    RunExists,
    RunFinished,
    RunNotFound,
    StepLimit,
)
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
from .strict import UnmediatedCall, UnmediatedCallWarning, strict

__all__ = [
    "ApprovalDenied",
    "ApprovalExpired",
    "ApprovalRequest",
    "ApprovalRequired",
    "Budget",
    "BudgetExceeded",
    "Capability",
    "CapabilityError",
    "CodeChanged",
    "ContextTooLarge",
    "DeadlineExceeded",
    "Divergence",
    "EffectContext",
    "EffectFailed",
    "EndorsementFailed",
    "Handle",
    "HandleMisuse",
    "JacklineError",
    "JournalTampered",
    "LabelSpec",
    "ManifestChanged",
    "Model",
    "NoPrice",
    "OversizedInput",
    "Policy",
    "PolicyViolation",
    "Refused",
    "Run",
    "RunExists",
    "RunFinished",
    "RunNotFound",
    "RunResult",
    "StepLimit",
    "SubRun",
    "Tool",
    "UnmediatedCall",
    "UnmediatedCallWarning",
    "__version__",
    "annotations",
    "approvals",
    "approve",
    "approve_if_untrusted",
    "assistant",
    "at_least",
    "at_most",
    "committed",
    "deny",
    "equals",
    "evals",
    "fields",
    "journal",
    "mcp",
    "mock",
    "models",
    "no_flow",
    "not_committed",
    "one_of",
    "pause",
    "playground",
    "poppy",
    "prefix",
    "readers",
    "replay",
    "requires_trusted",
    "resolve",
    "resume",
    "simulate",
    "start",
    "strict",
    "system",
    "telemetry",
    "tool",
    "trusted",
    "unknown",
    "untrusted",
    "user",
]
