/**
 * Jackline errors. They mirror `jackline.errors` in Python: the same classes,
 * the same hierarchy and the same fields (in camelCase).
 */

import { modelMessage } from "../native/index.js";

/** A finding from the policy: which rule matched, and why. */
export interface Finding {
  rule: string;
  message: string;
  [key: string]: unknown;
}

/** A refusal as the kernel records it. */
export interface RefusalData {
  code: string;
  message: string;
  dimension?: string | null;
  needed?: number | null;
  available?: number | null;
  findings?: Finding[] | null;
  model_message?: string | null;
  [key: string]: unknown;
}

/** Base class for Jackline errors. */
export class JacklineError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = new.target.name;
  }
}

/** A replay doesn't match its recording. */
export class Divergence extends JacklineError {}

/** A run with this ID is already in the journal. */
export class RunExists extends JacklineError {}

/** No run with this ID is in the journal. */
export class RunNotFound extends JacklineError {}

/** A journal's hash chain is broken: it was damaged or edited. */
export class JournalTampered extends JacklineError {}

/** The run was recorded with different code (spec G9). */
export class CodeChanged extends JacklineError {}

/** The run already finished and can't be resumed. */
export class RunFinished extends JacklineError {}

/**
 * An LLM call or tool failed.
 *
 * Thrown the same way live and in replay, so agent code that handles a
 * failure behaves identically when the run is replayed. In a live run the
 * original error is available as `cause`.
 */
export class EffectFailed extends JacklineError {
  readonly errorType: string;
  readonly identity: string;
  /** The failure's message, without the error type and call identity. */
  readonly detail: string;

  constructor(errorType: string, message: string, identity: string, options?: ErrorOptions) {
    super(`${errorType} at ${identity}: ${message}`, options);
    this.errorType = errorType;
    this.detail = message;
    this.identity = identity;
  }
}

/** `run.agent()` reached `maxSteps` while the model was still calling tools. */
export class StepLimit extends JacklineError {}

/**
 * Strict mode refused a direct network call from host code.
 *
 * Thrown by `strict()` in refuse mode when code outside a Jackline-mediated
 * effect opens a TCP socket. Call the service through a tool or model adapter.
 */
export class UnmediatedCall extends JacklineError {}

/** A handle was used as if it were a plain value. Use `run.reveal(handle)`. */
export class HandleMisuse extends JacklineError {}

/**
 * The kernel refused an effect before it ran. Nothing was sent or charged.
 *
 * Refusals are journaled, and a replay refuses at the same point in the same way.
 */
export class Refused extends JacklineError {
  readonly code: string;
  readonly dimension: string | null;
  readonly needed: number | null;
  readonly available: number | null;
  readonly findings: Finding[];
  /** What to tell a model about this refusal: fixed text, never the arguments. */
  readonly modelMessage: string;
  readonly identity: string | null;
  /** The refusal exactly as the kernel recorded it. */
  readonly refusal: RefusalData;

  constructor(refusal: RefusalData, identity: string | null = null) {
    super(refusal.message);
    this.refusal = refusal;
    this.code = refusal.code;
    this.dimension = refusal.dimension ?? null;
    this.needed = refusal.needed ?? null;
    this.available = refusal.available ?? null;
    this.findings = refusal.findings ?? [];
    this.modelMessage = refusal.model_message ?? modelMessage(refusal.code);
    this.identity = identity;
  }
}

/** The effect's worst-case cost doesn't fit in what's left of the budget. */
export class BudgetExceeded extends Refused {}

/** The run's wall-clock deadline has passed, or a call ran past it. */
export class DeadlineExceeded extends BudgetExceeded {}

/** A money budget is set, but no price is known for the model. Pass `prices`. */
export class NoPrice extends Refused {}

/** The call's input may exceed the per-call `contextTokens` limit. */
export class ContextTooLarge extends BudgetExceeded {}

/** A tool result larger than `maxToolResultTokens` was passed to a model. */
export class OversizedInput extends Refused {}

/** The tool wasn't granted, or the call is outside what its capability allows. */
export class CapabilityError extends Refused {}

/** A pinned tool (for example from an MCP server) changed its name, description or schema. */
export class ManifestChanged extends CapabilityError {}

/** The policy refused the call. `explain()` says which rule and why. */
export class PolicyViolation extends Refused {
  explain(): string {
    const lines = [this.message];
    if (this.findings.length > 0) {
      lines.push(
        "",
        "To allow it: trust the data first (run.endorse with a check), get the value from a trusted",
        "tool instead, or change the rule (for example otherwise: 'approve').",
      );
    }
    return lines.join("\n");
  }
}

/**
 * The policy (or `cap.requiringApproval()`) wants a human to approve this
 * call, and the run has no `approver`. Pass one to `start` or `resume`.
 */
export class ApprovalRequired extends PolicyViolation {}

/** A human said no to this call. */
export class ApprovalDenied extends Refused {}

/** Nobody decided before the approval request expired. */
export class ApprovalExpired extends Refused {}

/** `run.endorse` was refused: the check wasn't trusted, or didn't return true. */
export class EndorsementFailed extends Refused {}

const BY_CODE: Record<string, new (refusal: RefusalData, identity?: string | null) => Refused> = {
  budget: BudgetExceeded,
  deadline: DeadlineExceeded,
  no_price: NoPrice,
  context_too_large: ContextTooLarge,
  oversized_input: OversizedInput,
  capability: CapabilityError,
  manifest_changed: ManifestChanged,
  policy: PolicyViolation,
  approval_required: ApprovalRequired,
  endorsement_failed: EndorsementFailed,
  approval_denied: ApprovalDenied,
  approval_expired: ApprovalExpired,
};

/** The right `Refused` subclass for a kernel refusal. */
export function refusedError(refusal: RefusalData, identity: string | null = null): Refused {
  const Cls = BY_CODE[refusal.code] ?? Refused;
  return new Cls(refusal, identity);
}

const BY_NATIVE_CODE: Record<string, new (message: string) => JacklineError> = {
  JACKLINE_DIVERGENCE: Divergence,
  JACKLINE_RUN_EXISTS: RunExists,
  JACKLINE_RUN_NOT_FOUND: RunNotFound,
  JACKLINE_JOURNAL_TAMPERED: JournalTampered,
  JACKLINE_CODE_CHANGED: CodeChanged,
  JACKLINE_RUN_FINISHED: RunFinished,
  JACKLINE_ERROR: JacklineError,
};

/** Turn an error thrown by the native kernel into a typed Jackline error. */
export function fromNative(err: unknown): unknown {
  if (!(err instanceof Error)) return err;
  const code = (err as Error & { code?: unknown }).code;
  if (code === "JACKLINE_REFUSED") {
    return refusedError(JSON.parse(err.message) as RefusalData);
  }
  if (code === "JACKLINE_INVALID") {
    return new TypeError(err.message);
  }
  const Cls = typeof code === "string" ? BY_NATIVE_CODE[code] : undefined;
  return Cls ? new Cls(err.message) : err;
}
