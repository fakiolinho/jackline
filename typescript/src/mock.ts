/**
 * Test doubles. Mocked effects pass through the kernel and are journaled like
 * real ones, marked as mocked (spec G7).
 */

import { Model, usageFromApi, type ModelResult, type ToolCall, type Usage } from "./run.js";

type Json = Record<string, unknown>;

/** A scripted response: the reply text, a full result, or an error to throw. */
export type MockResponse = string | Partial<ModelResult> | Error;

export interface MockOptions {
  name?: string;
  /**
   * Make the mock cost money as if it were this model (for example
   * `"claude-opus-5-5"`), so budget behaviour can be tested without an API key.
   */
  priceAs?: string | null;
  maxTokens?: number;
}

/**
 * A model that answers from a script.
 *
 * Without `usage` in a response, usage is simulated: about four bytes per
 * input token and four characters per output token. `calls` records every
 * request it received.
 */
export class MockModel extends Model {
  override mocked = true;
  readonly calls: Json[] = [];
  private readonly responses: MockResponse[];

  constructor(responses: Iterable<MockResponse>, options: MockOptions = {}) {
    super();
    this.responses = [...responses];
    this.target = `mock:${options.name ?? "mock"}`;
    this.priceKey = options.priceAs ?? null;
    this.defaultMaxTokens = options.maxTokens ?? 1024;
  }

  execute(request: Json): Promise<ModelResult> {
    return Promise.resolve().then(() => this.answer(request));
  }

  private answer(request: Json): ModelResult {
    this.calls.push(request);
    if (this.responses.length === 0) {
      throw new Error(`${this.target} received more calls than scripted responses`);
    }
    const next = this.responses.shift()!;
    if (next instanceof Error) throw next;
    const response: Json = typeof next === "string" ? { text: next, stop_reason: "end_turn" } : { ...next };
    const calls = (response.tool_calls as ToolCall[] | undefined) ?? [];
    response.tool_calls ??= calls;
    response.content ??= [
      ...(response.text ? [{ type: "text", text: response.text }] : []),
      ...calls.map((c) => ({ type: "tool_use", id: c.id, name: c.name, input: c.input ?? {} })),
    ];
    response.stop_reason ??= calls.length ? "tool_use" : "end_turn";
    response.text ??= "";
    response.model ??= this.priceKey ?? this.target;
    response.raw ??= null;
    if (!("usage" in response)) {
      const promptBytes = Buffer.byteLength(JSON.stringify(request.messages ?? []), "utf8");
      response.usage = {
        input_tokens: Math.floor(promptBytes / 4) + 1,
        output_tokens: Math.min(
          Math.floor(String(response.text).length / 4) + 1,
          Math.trunc(Number(request.max_tokens ?? this.defaultMaxTokens)),
        ),
      };
    }
    return response as ModelResult;
  }

  override usage(result: ModelResult): Usage | null {
    return usageFromApi(result.usage, this.priceKey);
  }
}

/** A model that answers from a script. */
export function model(responses: Iterable<MockResponse>, options: MockOptions = {}): MockModel {
  return new MockModel(responses, options);
}

let ids = 0;

/** A scripted reply in which the model calls one tool. */
export function toolCall(name: string, input: Json = {}, text = ""): Partial<ModelResult> {
  ids += 1;
  return { text, tool_calls: [{ id: `toolu_mock_${ids}`, name, input }] };
}
