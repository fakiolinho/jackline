/** Freeze guards for the public TypeScript API: documented runtime exports stay available. */

import { describe, expect, it } from "vitest";
import * as jl from "../src/index.js";

const FROZEN_RUNTIME = [
  "approvals",
  "journal",
  "mcp",
  "mock",
  "models",
  "approve",
  "committed",
  "deny",
  "notCommitted",
  "pause",
  "unknown",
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
  "strict",
  "Journal",
  "PRICE_TABLE_VERSION",
  "canonicalHex",
  "version",
  "LabelSpec",
  "Policy",
  "approveIfUntrusted",
  "atLeast",
  "atMost",
  "equals",
  "fields",
  "noFlow",
  "oneOf",
  "prefix",
  "readers",
  "requiresTrusted",
  "trusted",
  "untrusted",
  "Capability",
  "Model",
  "Run",
  "SubRun",
  "Tool",
  "assistant",
  "estimateInputTokens",
  "isHandle",
  "replay",
  "resolve",
  "resume",
  "start",
  "system",
  "tool",
  "user",
  "ValidationError",
  "strictSchema",
];

const FROZEN_RUN_METHODS = [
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
];

describe("public TypeScript API freeze", () => {
  it("keeps every frozen runtime export", () => {
    const exports = jl as unknown as Record<string, unknown>;
    const missing = FROZEN_RUNTIME.filter((name) => !(name in exports) || exports[name] === undefined);
    expect(missing).toEqual([]);
  });

  it("keeps every frozen Run method", () => {
    const methods = jl.Run.prototype as unknown as Record<string, unknown>;
    const missing = FROZEN_RUN_METHODS.filter((name) => typeof methods[name] !== "function");
    expect(missing).toEqual([]);
  });

  it("keeps Journal and approvals helpers", () => {
    for (const name of ["entries", "runs"]) {
      expect(typeof (jl.Journal.prototype as unknown as Record<string, unknown>)[name]).toBe("function");
    }
    for (const name of ["entries", "memory", "open", "runs"]) {
      expect(typeof (jl.journal as unknown as Record<string, unknown>)[name]).toBe("function");
    }
  });
});
