/**
 * Optional, dependency-free instrument helpers for common SDK clients and
 * vector stores. Instrument the specific client you pass in; nothing is
 * patched globally. Wrapped methods preserve arguments, return values and
 * errors while recording OpenInference-shaped spans in the active telemetry
 * pipeline.
 */

import * as telemetry from "./telemetry.js";

type AnyRecord = Record<string, unknown>;
type AnyFn = (...args: unknown[]) => unknown;

function isRecord(value: unknown): value is AnyRecord {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function get(obj: unknown, key: string): unknown {
  return isRecord(obj) ? obj[key] : undefined;
}

function stringValue(value: unknown, fallback = ""): string {
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  return fallback;
}

function normalizeUsage(usage: unknown): AnyRecord | undefined {
  if (!isRecord(usage)) return undefined;
  const out: AnyRecord = {};
  const prompt = usage.input_tokens ?? usage.prompt_tokens;
  const completion = usage.output_tokens ?? usage.completion_tokens;
  if (typeof prompt === "number") out.input_tokens = prompt;
  if (typeof completion === "number") out.output_tokens = completion;
  if (typeof usage.total_tokens === "number") out.total_tokens = usage.total_tokens;
  const cached =
    usage.cache_read_input_tokens ?? usage.cached_tokens ?? get(usage.input_tokens_details, "cached_tokens");
  if (typeof cached === "number") out.cache_read_input_tokens = cached;
  return Object.keys(out).length ? out : undefined;
}

function textBlocks(content: unknown): string {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    return content
      .map((block) => {
        if (typeof block === "string") return block;
        const text = get(block, "text");
        if (typeof text === "string") return text;
        if (get(block, "type") === "tool_use") {
          return `[tool_use ${stringValue(get(block, "name"))}: ${JSON.stringify(get(block, "input") ?? {})}]`;
        }
        return "";
      })
      .filter(Boolean)
      .join("\n");
  }
  return typeof content === "number" || typeof content === "boolean" ? String(content) : "";
}

function normalizeLlmResponse(response: unknown, fallbackModel: string): AnyRecord {
  const out: AnyRecord = isRecord(response) ? { ...response } : {};
  const responseModel = get(response, "model");
  out.model = typeof responseModel === "string" && responseModel ? responseModel : fallbackModel;
  const choices = get(response, "choices");
  let text: unknown = get(response, "text");
  let stopReason = get(response, "stop_reason");
  if (Array.isArray(choices) && choices.length) {
    const first = (choices as unknown[])[0];
    const message = get(first, "message");
    if (text === undefined) text = message !== undefined ? get(message, "content") : get(first, "text");
    if (stopReason === undefined) stopReason = get(first, "finish_reason");
  }
  if (text === undefined) {
    const content = get(response, "content");
    text = content !== undefined ? content : get(response, "output_text");
  }
  if (text !== undefined) out.text = typeof text === "string" ? text : textBlocks(text);
  if (stopReason !== undefined) out.stop_reason = stopReason;
  const usage = normalizeUsage(get(response, "usage"));
  if (usage) out.usage = usage;
  return out;
}

interface LlmCall {
  model: string;
  input: AnyRecord;
}

function readLlmCall(args: unknown[], provider: string, label: string): LlmCall {
  const first = args[0];
  const options = isRecord(first) && args.length >= 1 ? first : {};
  const model =
    stringValue(options.model) || stringValue(options.model_name) || (typeof first === "string" ? first : "unknown");
  const input: AnyRecord = { model };
  const messages = options.messages ?? options.input;
  if (messages !== undefined) input.messages = messages;
  if (options.system !== undefined) input.system = options.system;
  if (options.tools !== undefined) input.tools = options.tools;
  input["jackline.provider"] = provider;
  input["jackline.instrumented"] = label;
  return { model, input };
}

function wrapLlmMethod(original: AnyFn, provider: string, label: string): AnyFn {
  if ((original as AnyFn & { __jacklineInstrumented?: boolean }).__jacklineInstrumented) return original;
  const wrapped = function (this: unknown, ...args: unknown[]): Promise<unknown> {
    const { model, input } = readLlmCall(args, provider, label);
    return telemetry.span(
      `llm:${provider}:${model}`,
      {
        kind: "LLM",
        input,
        attributes: { "llm.model_name": model, "jackline.instrumented": label },
      },
      async (span) => {
        const result = await original.apply(this, args);
        const normalized = normalizeLlmResponse(result, model);
        span.output = normalized;
        const responseModel = typeof normalized.model === "string" ? normalized.model : model;
        telemetry.enrichLlm(span, normalized, `${provider}:${responseModel}`);
        return result;
      },
    );
  };
  (wrapped as AnyFn & { __jacklineInstrumented?: boolean }).__jacklineInstrumented = true;
  return wrapped;
}

function wrapMethod(target: unknown, method: string, provider: string, label: string): boolean {
  if (!isRecord(target)) return false;
  const fn = target[method];
  if (typeof fn !== "function") return false;
  target[method] = wrapLlmMethod(fn as AnyFn, provider, label);
  return true;
}

/** Wrap an OpenAI/OpenAI-compatible client's chat/responses create methods. */
export function instrumentOpenAI<T>(client: T, options: { name?: string; provider?: string } = {}): T {
  const label = options.name ?? "openai";
  const provider = options.provider ?? "openai";
  const record = client as unknown as AnyRecord;
  let wrapped = false;
  const completions = get(get(record, "chat"), "completions");
  if (wrapMethod(completions, "create", provider, label)) wrapped = true;
  if (wrapMethod(get(record, "responses"), "create", provider, label)) wrapped = true;
  if (!wrapped) throw new Error("object does not expose chat.completions.create or responses.create");
  return client;
}

/** Wrap an Anthropic client's messages.create method with LLM spans. */
export function instrumentAnthropic<T>(client: T, options: { name?: string; provider?: string } = {}): T {
  const label = options.name ?? "anthropic";
  const provider = options.provider ?? "anthropic";
  const messages = get(client, "messages");
  if (!wrapMethod(messages, "create", provider, label)) throw new Error("object does not expose messages.create");
  return client;
}

/** Wrap an MCP client session's callTool (or call_tool) with TOOL spans. */
export function instrumentMcp<T>(session: T, options: { name?: string } = {}): T {
  const label = options.name ?? "mcp";
  const target = session as unknown as AnyRecord;
  const method =
    typeof target.callTool === "function" ? "callTool" : typeof target.call_tool === "function" ? "call_tool" : null;
  if (method === null) throw new Error("object does not expose callTool");
  const original = target[method] as AnyFn;
  if ((original as AnyFn & { __jacklineInstrumented?: boolean }).__jacklineInstrumented) return session;
  const wrapped = async function (this: unknown, ...args: unknown[]): Promise<unknown> {
    const first = args[0];
    const name = isRecord(first) ? stringValue(first.name, "tool") : stringValue(first, "tool");
    const argumentsValue = isRecord(first) ? (first.arguments ?? {}) : (args[1] ?? {});
    return telemetry.span(
      `tool:mcp:${label}/${name}`,
      { kind: "TOOL", input: argumentsValue, attributes: { "tool.name": name, "jackline.instrumented": label } },
      async (span) => {
        const result = await original.apply(this, args);
        span.output = result;
        return result;
      },
    );
  };
  (wrapped as AnyFn & { __jacklineInstrumented?: boolean }).__jacklineInstrumented = true;
  target[method] = wrapped;
  return session;
}

const VECTOR_METHODS = ["query", "similaritySearch", "similarity_search", "search", "getRelevantDocuments"] as const;

/** Wrap common vector-store search methods with RETRIEVER spans. */
export function instrumentVectorStore<T>(store: T, options: { name?: string } = {}): T {
  const label = options.name ?? "vector";
  const target = store as unknown as AnyRecord;
  let wrapped = false;
  for (const method of VECTOR_METHODS) {
    const original = target[method];
    if (typeof original !== "function") continue;
    const originalFn = original as AnyFn;
    if ((originalFn as AnyFn & { __jacklineInstrumented?: boolean }).__jacklineInstrumented) {
      wrapped = true;
      continue;
    }
    const wrappedFn = async function (this: unknown, ...args: unknown[]): Promise<unknown> {
      const input = args.length === 0 ? undefined : args.length === 1 ? args[0] : { args: [...args] };
      return telemetry.span(
        `retriever:${label}.${method}`,
        {
          kind: "RETRIEVER",
          input,
          attributes: { "retriever.name": `${label}.${method}`, "jackline.instrumented": label },
        },
        async (span) => {
          const result = await originalFn.apply(this, args);
          span.output = result;
          return result;
        },
      );
    };
    (wrappedFn as AnyFn & { __jacklineInstrumented?: boolean }).__jacklineInstrumented = true;
    target[method] = wrappedFn;
    wrapped = true;
  }
  if (!wrapped) throw new Error("object does not expose a query/similaritySearch/search method");
  return store;
}

/** Auto-detect and wrap an OpenAI, Anthropic, MCP or vector-store client. */
export function instrumentClient<T>(client: T, options: { name?: string } = {}): T {
  const label = options.name ?? "client";
  const record = client as unknown as AnyRecord;
  if (get(get(record, "chat"), "completions") !== undefined) return instrumentOpenAI(client, { name: label });
  if (isRecord(get(record, "messages")) && typeof get(get(record, "messages"), "create") === "function") {
    return instrumentAnthropic(client, { name: label });
  }
  if (typeof record.callTool === "function" || typeof record.call_tool === "function") {
    return instrumentMcp(client, { name: label });
  }
  return instrumentVectorStore(client, { name: label });
}

/** Wrap an async function as a named OpenInference span. */
export function traced<TArgs extends unknown[], TResult>(
  name: string,
  kind: "AGENT" | "LLM" | "TOOL" | "RETRIEVER" | "CHAIN",
  fn: (...args: TArgs) => Promise<TResult>,
): (...args: TArgs) => Promise<TResult> {
  return async (...args: TArgs): Promise<TResult> =>
    telemetry.span(name, { kind, input: { args }, attributes: { "code.function": name } }, async (span) => {
      const result = await fn(...args);
      span.output = result;
      return result;
    });
}
