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

import { withMediatedEffect } from "./strict.js";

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
let capturePayloads = false;
let otlpEndpoint: string | null = null;
let otlpHeaders: Record<string, string> = {};
let serviceName = "jackline";
let otlpPending: Promise<void> = Promise.resolve();

function envOtlp(): string | null {
  for (const name of [
    "JACKLINE_TRACE_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
  ]) {
    const value = process.env[name];
    if (value) return value;
  }
  return null;
}

function otlpUrl(): string | null {
  const endpoint = (otlpEndpoint ?? envOtlp() ?? "").trim();
  if (!endpoint) return null;
  return endpoint.endsWith("/v1/traces") ? endpoint : `${endpoint.replace(/\/+$/, "")}/v1/traces`;
}

function otlpHeadersFor(): Record<string, string> {
  const headers: Record<string, string> = { "content-type": "application/x-protobuf", ...otlpHeaders };
  for (const item of (process.env.OTEL_EXPORTER_OTLP_HEADERS ?? "").split(",")) {
    const eq = item.indexOf("=");
    if (eq > 0) {
      const key = item.slice(0, eq).trim();
      if (!(key in headers)) headers[key] = item.slice(eq + 1).trim();
    }
  }
  return headers;
}

function active(): boolean {
  return enabled || Boolean(process.env.JACKLINE_TRACE_FILE) || otlpUrl() !== null;
}

function sinkPath(): string | null {
  if (tracePath !== null) return tracePath;
  return process.env.JACKLINE_TRACE_FILE || null;
}

function payloadsEnabled(): boolean {
  const override = process.env.JACKLINE_TRACE_PAYLOADS;
  if (override !== undefined) {
    return ["1", "true", "yes", "on"].includes(override.trim().toLowerCase());
  }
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

export interface TelemetryOptions {
  capturePayloads?: boolean;
  enabled?: boolean;
  otlpEndpoint?: string;
  otlpHeaders?: Record<string, string>;
  serviceName?: string;
}

export function configure(path?: string, options: TelemetryOptions = {}): void {
  enabled = options.enabled ?? true;
  tracePath = path ?? null;
  capturePayloads = options.capturePayloads ?? true;
  otlpEndpoint = options.otlpEndpoint ?? null;
  otlpHeaders = { ...(options.otlpHeaders ?? {}) };
  serviceName = options.serviceName ?? "jackline";
  if (tracePath !== null) mkdirSync(dirname(tracePath), { recursive: true });
}

export function disable(): void {
  enabled = false;
}

/** Clear configuration and in-memory spans (for tests). */
export function reset(): void {
  enabled = false;
  tracePath = null;
  capturePayloads = false;
  otlpEndpoint = null;
  otlpHeaders = {};
  recentSpans.length = 0;
}

/** Wait for queued OTLP exports to finish (useful in tests and shutdown). */
export async function flush(): Promise<void> {
  await otlpPending;
}

export function recent(): RecordedSpan[] {
  return [...recentSpans];
}

function pbVarint(n: number | bigint): Buffer {
  let value = typeof n === "bigint" ? n : BigInt(Math.max(0, Math.trunc(n)));
  const out: number[] = [];
  for (;;) {
    const byte = Number(value & 0x7fn);
    value >>= 7n;
    if (value > 0n) out.push(byte | 0x80);
    else {
      out.push(byte);
      return Buffer.from(out);
    }
  }
}

function pbTag(field: number, wire: number): Buffer {
  return pbVarint((field << 3) | wire);
}

function pbVarintField(field: number, n: number | bigint): Buffer {
  return Buffer.concat([pbTag(field, 0), pbVarint(n)]);
}

function pbFixed64(field: number, n: number): Buffer {
  const buf = Buffer.alloc(8);
  buf.writeBigUInt64LE(BigInt(Math.max(0, Math.trunc(n))));
  return Buffer.concat([pbTag(field, 1), buf]);
}

function pbDouble(field: number, n: number): Buffer {
  const buf = Buffer.alloc(8);
  buf.writeDoubleLE(n);
  return Buffer.concat([pbTag(field, 1), buf]);
}

function pbBytes(field: number, data: Buffer): Buffer {
  return Buffer.concat([pbTag(field, 2), pbVarint(data.length), data]);
}

function pbString(field: number, text: string): Buffer {
  return pbBytes(field, Buffer.from(text, "utf8"));
}

function anyValue(value: unknown): Buffer {
  if (typeof value === "boolean") return pbVarintField(2, value ? 1 : 0);
  if (typeof value === "number" && Number.isInteger(value)) return pbVarintField(3, value);
  if (typeof value === "number") return pbDouble(4, value);
  return pbString(1, typeof value === "string" ? value : JSON.stringify(value));
}

function keyValue(key: string, value: unknown): Buffer {
  return Buffer.concat([pbString(1, key), pbBytes(2, anyValue(value))]);
}

function otlpSpan(payload: RecordedSpan): Buffer {
  const body: Buffer[] = [
    pbBytes(1, Buffer.from(payload.trace_id, "hex")),
    pbBytes(2, Buffer.from(payload.span_id, "hex")),
  ];
  if (payload.parent_span_id) body.push(pbBytes(4, Buffer.from(payload.parent_span_id, "hex")));
  body.push(pbString(5, payload.name));
  body.push(pbVarintField(6, 1));
  body.push(pbFixed64(7, payload.start_ms * 1_000_000));
  body.push(pbFixed64(8, payload.end_ms * 1_000_000));
  for (const [key, value] of Object.entries(payload.attributes)) {
    if (value !== null && value !== undefined) body.push(pbBytes(9, keyValue(key, value)));
  }
  const status = [pbVarintField(1, payload.status === "ERROR" ? 2 : 1)];
  if (payload.error) status.push(pbString(2, payload.error));
  body.push(pbBytes(15, Buffer.concat(status)));
  const resource = pbBytes(1, keyValue("service.name", serviceName));
  const scope = Buffer.concat([pbString(1, "jackline"), pbString(2, "0.8")]);
  const scopeSpans = Buffer.concat([pbBytes(1, scope), pbBytes(2, Buffer.concat(body))]);
  const resourceSpans = Buffer.concat([pbBytes(1, resource), pbBytes(2, scopeSpans)]);
  return pbBytes(1, resourceSpans);
}

function enqueueOtlp(payload: RecordedSpan): Promise<void> | null {
  const url = otlpUrl();
  if (!url) return null;
  const send = () =>
    withMediatedEffect(() =>
      fetch(url, {
        method: "POST",
        headers: otlpHeadersFor(),
        body: new Uint8Array(otlpSpan(payload)),
      }),
    )
      .then((response) => {
        void response.arrayBuffer().catch(() => undefined);
      })
      .catch(() => undefined);
  otlpPending = otlpPending.then(send, send);
  return otlpPending;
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
    if (span.input !== null && span.input !== undefined) {
      span.attributes["input.value"] ??= JSON.stringify(span.input);
      span.attributes["input.mime_type"] ??= "application/json";
    }
    const boundedOutput = bounded(span.output);
    if (boundedOutput !== null && boundedOutput !== undefined) {
      span.attributes["output.value"] ??= JSON.stringify(boundedOutput);
      span.attributes["output.mime_type"] ??= "application/json";
    }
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
      output: boundedOutput,
      attributes: span.attributes,
    };
    recentSpans.push(payload);
    if (recentSpans.length > 10_000) recentSpans.shift();
    const path = sinkPath();
    if (path !== null) {
      try {
        // Traces can hold prompts/tool payloads: create the file owner-only (0600).
        appendFileSync(path, `${JSON.stringify(payload)}\n`, { encoding: "utf8", mode: 0o600 });
      } catch {
        // Tracing must never break the agent.
      }
    }
    void enqueueOtlp(payload);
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

/** Attach OpenInference LLM metadata (provider, model, token counts). */
export function enrichLlm(span: Span, output: unknown, target: string): void {
  if (output === null || typeof output !== "object") return;
  const record = output as Record<string, unknown>;
  if (typeof record.model === "string" && record.model) span.setAttribute("llm.model_name", record.model);
  const prefix = target.split(":", 1)[0]?.toLowerCase() ?? "";
  const system =
    prefix === "gemini" || prefix === "google"
      ? "google"
      : ["openai", "anthropic", "bedrock"].includes(prefix)
        ? prefix
        : prefix || "unknown";
  if (span.attributes["llm.system"] === undefined) span.attributes["llm.system"] = system;
  const usage = record.usage;
  if (usage === null || typeof usage !== "object") return;
  const u = usage as Record<string, unknown>;
  const num = (v: unknown): number | undefined => (typeof v === "number" ? v : undefined);
  const details =
    u.input_tokens_details !== null && typeof u.input_tokens_details === "object"
      ? (u.input_tokens_details as Record<string, unknown>)
      : {};
  const prompt = num(u.input_tokens) ?? num(u.prompt_tokens) ?? num(u.promptTokens);
  const completion = num(u.output_tokens) ?? num(u.completion_tokens) ?? num(u.completionTokens);
  const cached =
    num(u.cache_read_input_tokens) ?? num(u.cached_tokens) ?? num(u.cacheReadInputTokens) ?? num(details.cached_tokens);
  if (prompt !== undefined) span.setAttribute("llm.token_count.prompt", prompt);
  if (completion !== undefined) span.setAttribute("llm.token_count.completion", completion);
  if (prompt !== undefined || completion !== undefined) {
    span.setAttribute("llm.token_count.total", (prompt ?? 0) + (completion ?? 0));
  }
  if (cached !== undefined) span.setAttribute("llm.token_count.prompt_details.cache_read", cached);
}
