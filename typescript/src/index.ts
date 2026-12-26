/**
 * Jackline: a safety line for AI agents.
 *
 * Every LLM call, tool call, approval and sub-agent goes through the Rust
 * kernel, which enforces budgets, capabilities, data-flow policy and human
 * approvals, and writes a hash-chained journal so runs can be replayed
 * offline and resumed safely after a crash.
 *
 * ```ts
 * import * as jl from "jackline";
 * ```
 *
 * See https://fakiolinho.github.io/jackline/typescript/
 */

export * as approvals from "./approvals.js";
export * as integrations from "./integrations.js";
export * as journal from "./journal.js";
export * as mcp from "./mcp.js";
export * as mock from "./mock.js";
export * as models from "./models.js";
export * as telemetry from "./telemetry.js";

export {
  approve,
  committed,
  deny,
  notCommitted,
  pauseDecision as pause,
  unknown,
  type ApprovalRequest,
  type Approver,
  type Decision,
  type Receipt,
} from "./approvals.js";
export {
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
  UnmediatedCall,
  type Finding,
  type RefusalData,
} from "./errors.js";
export { Journal, type JournalEntry, type JournalLike } from "./journal.js";
export { PRICE_TABLE_VERSION, canonicalHex, kernelVersion as version } from "./native.js";
export {
  LabelSpec,
  Policy,
  approveIfUntrusted,
  atLeast,
  atMost,
  blockSource,
  document,
  equals,
  fields,
  noFlow,
  oneOf,
  prefix,
  readers,
  requiresTrusted,
  sourceTag,
  trusted,
  untrusted,
  type Constraint,
  type Label,
  type Readers,
  type Rule,
} from "./policy.js";
export {
  Capability,
  Model,
  Run,
  SubRun,
  Tool,
  assistant,
  estimateInputTokens,
  isHandle,
  replay,
  resolve,
  resume,
  start,
  system,
  tool,
  user,
  type Agent,
  type AgentOptions,
  type Budget,
  type CallArgs,
  type CostBound,
  type EffectClass,
  type EffectContext,
  type Handle,
  type InDoubtCall,
  type LlmOptions,
  type MaybeHandle,
  type Message,
  type ModelResult,
  type NarrowOptions,
  type Reconcile,
  type ResumeOptions,
  type RunResult,
  type RunStatus,
  type Spend,
  type StartOptions,
  type ToolCall,
  type ToolOptions,
  type Usage,
} from "./run.js";
export { strict, type StrictOptions } from "./strict.js";
export { ValidationError, strictSchema, type JsonSchema } from "./schema.js";

export { buildGateArgs, parseGateReport, runGate, type GateOptions, type GateResult } from "./gate.js";
