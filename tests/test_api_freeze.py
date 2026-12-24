"""Freeze guards for the public Python API: names documented for 1.0 stay available.

Additive exports are allowed; renaming or removing one of these is a breaking
change and needs a major version and changelog entry. See
docs/reference/versioning.md.
"""

from __future__ import annotations

import jackline as jl

FROZEN_PUBLIC = {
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
    "approvals",
    "approve",
    "approve_if_untrusted",
    "assistant",
    "at_least",
    "at_most",
    "committed",
    "deny",
    "equals",
    "fields",
    "journal",
    "mcp",
    "mock",
    "models",
    "no_flow",
    "not_committed",
    "one_of",
    "pause",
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
    "tool",
    "trusted",
    "unknown",
    "untrusted",
    "user",
}

FROZEN_RUN_METHODS = {
    "agent",
    "call",
    "declassify",
    "endorse",
    "grant",
    "llm",
    "now",
    "random",
    "reveal",
    "spawn",
    "uuid",
    "gather",
}


def test_public_python_exports_are_frozen():
    assert len(jl.__all__) == len(set(jl.__all__))
    missing = FROZEN_PUBLIC - set(jl.__all__)
    assert not missing, f"removed public Python API names: {sorted(missing)}"
    for name in FROZEN_PUBLIC:
        assert hasattr(jl, name), f"jackline.{name} is missing"
    missing_methods = FROZEN_RUN_METHODS - set(dir(jl.Run))
    assert not missing_methods, f"removed Run methods: {sorted(missing_methods)}"
    for name in ("entries", "memory", "runs"):
        assert hasattr(jl.journal, name), f"jackline.journal.{name} is missing"
    for name in ("anthropic",):
        assert hasattr(jl.models, name), f"jackline.models.{name} is missing"
