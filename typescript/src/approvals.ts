/** Human approvals (spec G5) and in-doubt receipts (spec G8). */

import type { Finding } from "./errors.js";
import type { Label } from "./policy.js";

/**
 * What a human is asked to approve. `summary` is written by the kernel from
 * the real call and its labels, never by the model (spec G5).
 */
export interface ApprovalRequest {
  readonly id: string;
  readonly tool: string;
  readonly args: Record<string, unknown>;
  readonly summary: string;
  /** Each argument's label: whether it's trusted and where it came from. */
  readonly argLabels: Record<string, Label>;
  /** The run's context label when the call was decided. */
  readonly callLabel: Label;
  readonly findings: Finding[];
  /** Binds the decision to these exact arguments and labels. */
  readonly digest: string;
  /** When the request expires, in milliseconds since the epoch. */
  readonly expiresAt: number;
}

/** @internal */
export function approvalRequestFromKernel(r: Record<string, unknown>): ApprovalRequest {
  return Object.freeze({
    id: r.approval_id as string,
    tool: r.target as string,
    args: (r.args as Record<string, unknown> | null) ?? {},
    summary: (r.summary as string | undefined) ?? "",
    argLabels: (r.arg_labels as Record<string, Label> | null) ?? {},
    callLabel: (r.call_label as Label | null) ?? ({} as Label),
    findings: (r.findings as Finding[] | null) ?? [],
    digest: (r.digest as string | undefined) ?? "",
    expiresAt: (r.expires_ms as number | null) ?? 0,
  });
}

export interface Decision {
  readonly kind: "approve" | "deny" | "pause";
  readonly by: string;
  readonly reason: string;
}

/** Allow this one call. It is single-use: it covers only this exact call. */
export function approve(options: { by?: string; reason?: string } = {}): Decision {
  return { kind: "approve", by: options.by ?? "", reason: options.reason ?? "" };
}

/** Refuse this call. The agent gets `ApprovalDenied`. */
export function deny(options: { reason?: string; by?: string } = {}): Decision {
  return { kind: "deny", by: options.by ?? "", reason: options.reason ?? "" };
}

/** Pause the run: `start` returns with status `"paused"` and the pending request. */
export function pauseDecision(): Decision {
  return { kind: "pause", by: "", reason: "" };
}

export type Approver = (request: ApprovalRequest) => Decision | Promise<Decision>;

/**
 * An approver that pauses the run. `start` returns with status `"paused"` and
 * the pending requests; continue later with
 * `resume(..., { approvals: { [request.id]: approve({ by }) } })`.
 */
export function pause(): Approver {
  return () => pauseDecision();
}

/** An approver that always gives the same answer. For tests. */
export function always(decision: Decision): Approver {
  return () => decision;
}

/** @internal */
export async function ask(approver: Approver, request: ApprovalRequest): Promise<Decision> {
  const d = await approver(request);
  if (d === null || typeof d !== "object" || !["approve", "deny", "pause"].includes(d.kind)) {
    throw new TypeError("an approver must return approve(), deny() or pause()");
  }
  return d;
}

// ---------------------------------------------------------------- in-doubt receipts

export interface Receipt {
  readonly kind: "committed" | "not_committed" | "unknown";
  readonly value: unknown;
}

/** The call did happen; `value` is what it returned. */
export function committed(value: unknown = null): Receipt {
  return { kind: "committed", value };
}

/** The call didn't happen. It may run again, with the same idempotency key. */
export function notCommitted(): Receipt {
  return { kind: "not_committed", value: null };
}

/** Can't tell. The run stops with status `"in_doubt"` for a person to settle. */
export function unknown(): Receipt {
  return { kind: "unknown", value: null };
}
