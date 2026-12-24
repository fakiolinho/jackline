/**
 * Lightweight OpenInference-shaped spans for local agent debugging.
 *
 * Off by default. Enable with `telemetry.configure(file)` or
 * `JACKLINE_TRACE_FILE=/path/to/traces.jsonl`.
 */

import { AsyncLocalStorage } from "node:async_hooks";
import { randomBytes } from "node:crypto";
import { appendFileSync, mkdirSync } from "node:fs";
import { dirname } from "node:path";

export type SpanKind = "AGENT" | "LLM" | "TOOL" | "RETRIEVER" | "CHAIN";

export interface Span {
  readonly traceId: string;
  readonly spanId: string;
  readonly parentSpanId: string | null;
  readonly name: string;
  readonly kind: string;
  readonly runId: string | null;
  readonly startMs: number;
  endMs: number;
  status: "OK" | "ERROR";
  error: string | null;
  input: unknown;
  output: unknown;
  attributes: Record<string, unknown>;
  setAttribute(key: string, value: unknown): void;
  setStatus(status: "OK" | "ERROR", error?: string): void;
}

interface Context {
  traceId: string;
  parentSpanId: string | null;
  runId: string | null;
}

interface RecordedSpan {
  trace_id: string;
  span_id: string;
  parent_span_id: string | null;
  name: string;
  kind: string;
  start_ms: number;
  end_ms: number;
  duration_ms: number;
  status: string;
  error: string | null;
  run_id: string | null;
  input: unknown;
  output: unknown;
  attributes: Record<string, unknown>;
}

const context = new AsyncLocalStorage<Context>();
const MAX_JSON = 32_000;
const recentSpans: RecordedSpan[] = [];

let enabled = false;
let tracePath: string | null = null;
let capturePayloads = true;

function active(): boolean {
  return enabled || Boolean(process.env.JACKLINE_TRACE_FILE);
}

function sinkPath(): string | null {
  if (tracePath !== null) return tracePath;
  return process.env.JACKLINE_TRACE_FILE || null;
}

function payloadsEnabled(): boolean {
  if (["0", "false", "no"].includes((process.env.JACKLINE_TRACE_PAYLOADS ?? "1").toLowerCase())) return false;
  return capturePayloads;
}

function jsonable(value: unknown): unknown {
  if (value === undefined) return null;
  try {
    return JSON.parse(JSON.stringify(value)) as unknown;
  } catch {
    return "unserializable";
  }
}

function bounded(value: unknown): unknown {
  if (!payloadsEnabled() || value === null || value === undefined) return null;
  const data = jsonable(value);
  const text = JSON.stringify(data);
  return text.length <= MAX_JSON ? data : `${text.slice(0, MAX_JSON - 1)}…`;
}

export function configure(path?: string, options: { capturePayloads?: boolean; enabled?: boolean } = {}): void {
  enabled = options.enabled ?? true;
  tracePath = path ?? null;
  capturePayloads = options.capturePayloads ?? true;
  if (tracePath !== null) mkdirSync(dirname(tracePath), { recursive: true });
}

export function disable(): void {
  enabled = false;
}

/** Clear configuration and in-memory spans (for tests). */
export function reset(): void {
  enabled = false;
  tracePath = null;
  capturePayloads = true;
  recentSpans.length = 0;
}

export function recent(): RecordedSpan[] {
  return [...recentSpans];
}

function makeSpan(name: string, kind: string, options: SpanOptions = {}): Span {
  const ctx = context.getStore();
  const traceId = options.traceId ?? ctx?.traceId ?? randomBytes(16).toString("hex");
  const spanId = randomBytes(8).toString("hex");
  const parentSpanId = options.parentSpanId !== undefined ? options.parentSpanId : (ctx?.parentSpanId ?? null);
  const runId = options.runId ?? ctx?.runId ?? null;
  const startMs = Date.now();
  let recorded = false;
  const span: Span = {
    traceId,
    spanId,
    parentSpanId,
    name,
    kind: kind.toUpperCase(),
    runId,
    startMs,
    endMs: startMs,
    status: "OK",
    error: null,
    input: bounded(options.input),
    output: null,
    attributes: {
      "openinference.span.kind": kind.toUpperCase(),
      "session.id": runId,
      ...(options.attributes ?? {}),
    },
    setAttribute(key, value) {
      span.attributes[key] = jsonable(value);
    },
    setStatus(status, error) {
      span.status = status;
      span.error = error ?? null;
    },
  };
  const record = () => {
    if (recorded) return;
    recorded = true;
    span.endMs = Date.now();
    const payload: RecordedSpan = {
      trace_id: span.traceId,
      span_id: span.spanId,
      parent_span_id: span.parentSpanId,
      name: span.name,
      kind: span.kind,
      start_ms: span.startMs,
      end_ms: span.endMs,
      duration_ms: Math.max(0, span.endMs - span.startMs),
      status: span.status,
      error: span.error,
      run_id: span.runId,
      input: span.input,
      output: bounded(span.output),
      attributes: span.attributes,
    };
    recentSpans.push(payload);
    if (recentSpans.length > 10_000) recentSpans.shift();
    const path = sinkPath();
    if (path !== null) {
      try {
        appendFileSync(path, `${JSON.stringify(payload)}\n`, "utf8");
      } catch {
        // Tracing must never break the agent.
      }
    }
  };
  (span as Span & { record: () => void }).record = record;
  return span;
}

export interface SpanOptions {
  kind?: string;
  runId?: string;
  traceId?: string;
  parentSpanId?: string | null;
  input?: unknown;
  attributes?: Record<string, unknown>;
}

export async function withSpan<T>(name: string, options: SpanOptions, fn: (span: Span) => T | Promise<T>): Promise<T> {
  const span = makeSpan(name, options.kind ?? "CHAIN", options);
  const record = (span as Span & { record: () => void }).record;
  if (!active()) return fn(span);
  const ctx: Context = { traceId: span.traceId, parentSpanId: span.spanId, runId: span.runId };
  try {
    return await context.run(ctx, () => fn(span));
  } catch (err) {
    span.setStatus(
      "ERROR",
      `${err instanceof Error ? err.name : typeof err}: ${err instanceof Error ? err.message : String(err)}`,
    );
    throw err;
  } finally {
    record();
  }
}

/** Public custom span API, async-friendly. */
export function span<T>(name: string, options: SpanOptions, fn: (span: Span) => T | Promise<T>): Promise<T> {
  return withSpan(name, options, fn);
}

export async function runSpan<T>(
  runId: string,
  mode: string,
  agentName: string,
  args: unknown[],
  fn: (span: Span) => Promise<T>,
): Promise<T> {
  return withSpan(
    `run ${runId}`,
    {
      kind: "AGENT",
      runId,
      input: args,
      attributes: { "jackline.run_id": runId, "jackline.mode": mode, "jackline.agent": agentName },
    },
    fn,
  );
}

export async function effectSpan<T>(
  runId: string,
  mode: string,
  effectKind: string,
  target: string,
  args: unknown,
  fn: (span: Span) => Promise<T>,
): Promise<T> {
  const kind = effectKind === "llm" ? "LLM" : effectKind === "tool" ? "TOOL" : "CHAIN";
  const attributes: Record<string, unknown> = {
    "jackline.run_id": runId,
    "jackline.mode": mode,
    "jackline.effect_kind": effectKind,
    "jackline.target": target,
  };
  if (effectKind === "llm") attributes["llm.model_name"] = target;
  if (effectKind === "tool") attributes["tool.name"] = target;
  return withSpan(`${effectKind}:${target}`, { kind, runId, input: args, attributes }, fn);
}
