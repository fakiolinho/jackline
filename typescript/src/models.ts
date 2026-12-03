/**
 * Model adapters.
 *
 * Jackline wraps the official provider SDKs rather than reimplementing them.
 * An adapter turns messages into the plain data that gets recorded and
 * hashed, and sends it with the developer's own client.
 */

import { Model, usageFromApi, type CostBound, type ModelResult, type Usage } from "./run.js";

export { Model };

type Json = Record<string, unknown>;

/** Models that accept server-side refusal fallbacks (`fallbacks: "default"`). */
const FALLBACK_MODELS = new Set([
  "claude-fable-5-2",
  "claude-fable-5-1",
  "claude-opus-5-5",
  "claude-opus-5",
  "claude-sonnet-5-5",
]);
const FALLBACK_BETA = "server-side-fallback-2026-07-01";

/**
 * The parts of an `@anthropic-ai/sdk` client the adapter uses. Pass a real
 * `new Anthropic()` client; tests can pass a fake with the same shape.
 */
/* eslint-disable @typescript-eslint/no-explicit-any -- the SDK's own parameter types */
export interface AnthropicClient {
  messages: {
    create(params: any): Promise<unknown>;
    countTokens?(params: any): Promise<{ input_tokens: number }>;
  };
  beta: { messages: { create(params: any): Promise<unknown> } };
}
/* eslint-enable @typescript-eslint/no-explicit-any */

/** Tool results must be text for the Messages API. */
function apiMessage(m: unknown): unknown {
  const msg = m as Json;
  if (!Array.isArray(msg.content)) return m;
  const blocks = (msg.content as unknown[]).map((b) => {
    const block = b as Json;
    if (block && typeof block === "object" && block.type === "tool_result" && typeof block.content !== "string") {
      return { ...block, content: JSON.stringify(block.content) };
    }
    return b;
  });
  return { ...msg, content: blocks };
}

function withoutNulls(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(withoutNulls);
  if (v && typeof v === "object") {
    return Object.fromEntries(
      Object.entries(v)
        .filter(([, x]) => x !== null && x !== undefined)
        .map(([k, x]) => [k, withoutNulls(x)]),
    );
  }
  return v;
}

/** The model declined the request (`stop_reason === "refusal"`). */
export class ModelRefused extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ModelRefused";
  }
}

export interface AnthropicOptions {
  /** Default `claude-opus-5-5`. */
  model?: string;
  /** Default 16,000. */
  maxTokens?: number;
  /**
   * Server-side refusal fallbacks: `"default"` (the default, for models that
   * support them) or `null` to turn them off.
   */
  fallbacks?: unknown;
  /**
   * Bound input with the API's token-counting endpoint instead of one token
   * per byte: tighter, at the cost of an extra request per call.
   */
  countTokens?: boolean;
}

/**
 * Calls Claude through the official `@anthropic-ai/sdk`.
 *
 * Pass your own client, so credentials, retries and timeouts stay under your
 * control. Server-side refusal fallbacks are on by default for models that
 * support them: if the model declines, the API retries on a fallback model
 * inside the same call. Pass `fallbacks: null` to turn it off. Prices,
 * including the fallback ceiling, are computed by the kernel.
 */
export class Anthropic extends Model {
  readonly model: string;
  readonly maxTokens: number;
  readonly fallbacks: unknown;
  readonly countTokens: boolean;

  constructor(
    readonly client: AnthropicClient,
    options: AnthropicOptions = {},
  ) {
    super();
    this.model = options.model ?? "claude-opus-5-5";
    this.maxTokens = options.maxTokens ?? 16_000;
    const fallbacks = options.fallbacks === undefined ? "default" : options.fallbacks;
    this.fallbacks = FALLBACK_MODELS.has(this.model) ? fallbacks : null;
    this.countTokens = options.countTokens ?? false;
    this.target = `anthropic:${this.model}`;
    this.priceKey = this.model;
  }

  /**
   * Worst-case cost. By default the input bound is a safe overestimate (one
   * token per byte). With `countTokens` it uses the API's token-counting
   * endpoint. With fallbacks on, the count gets a 35% margin, since a
   * fallback model may tokenize differently.
   */
  override costRequest(request: Json): CostBound | Promise<CostBound> {
    const bound = super.costRequest(request) as CostBound;
    if (!this.countTokens) return bound;
    return (async () => {
      const params: Json = {};
      for (const k of ["model", "messages", "system"]) if (k in request) params[k] = request[k];
      if (!this.client.messages.countTokens) throw new TypeError("this client can't count tokens");
      const counted = (await this.client.messages.countTokens(params)).input_tokens;
      return {
        ...bound,
        inputTokens: this.fallbacks !== null ? Math.trunc(counted * 1.35) + 1 : counted,
      };
    })();
  }

  override usage(result: ModelResult): Usage | null {
    const u = result.usage;
    if (!u || Object.keys(u).length === 0) return null;
    // A server-side fallback may have answered: price what actually ran.
    return usageFromApi(u, result.model ?? null);
  }

  override request(messages: unknown[], options: Json): Json {
    // Leading system messages become the top-level `system` parameter.
    const systemParts: string[] = [];
    const rest = [...messages];
    while (rest.length && (rest[0] as Json).role === "system") systemParts.push(String((rest.shift() as Json).content));
    const { max_tokens, output_schema, ...other } = options;
    const req: Json = {
      model: this.model,
      max_tokens: max_tokens ?? this.maxTokens,
      messages: rest.map(apiMessage),
    };
    if (systemParts.length) req.system = systemParts.join("\n\n");
    if (this.fallbacks !== null) req.fallbacks = this.fallbacks;
    if (output_schema !== undefined) {
      // Structured outputs: the model must return JSON matching the schema.
      req.output_config = { format: { type: "json_schema", schema: output_schema } };
    }
    return { ...req, ...other };
  }

  async execute(request: Json): Promise<ModelResult> {
    const { fallbacks, ...params } = request;
    const response =
      fallbacks !== undefined && fallbacks !== null
        ? await this.client.beta.messages.create({ ...params, betas: [FALLBACK_BETA], fallbacks })
        : await this.client.messages.create(params);
    // Plain data only: SDK responses may carry extra non-JSON properties.
    const raw = JSON.parse(JSON.stringify(response)) as Json;
    if (raw.stop_reason === "refusal") throw new ModelRefused(`${String(raw.model)} declined the request`);
    // Passed back unchanged on the next turn, thinking blocks included.
    const content = withoutNulls(raw.content ?? []) as Json[];
    const text = content
      .filter((b) => b.type === "text")
      .map((b) => String(b.text))
      .join("");
    const toolCalls = content
      .filter((b) => b.type === "tool_use")
      .map((b) => ({ id: b.id as string, name: b.name as string, input: b.input as Json }));
    return {
      text,
      stop_reason: raw.stop_reason as string,
      model: raw.model as string,
      usage: (raw.usage as Record<string, number> | undefined) ?? null,
      content,
      tool_calls: toolCalls,
      raw,
    };
  }
}

/** Shorthand for `new Anthropic(client, options)`. */
export function anthropic(client: AnthropicClient, options: AnthropicOptions = {}): Anthropic {
  return new Anthropic(client, options);
}
