/** The Anthropic adapter, tested against a fake client (no API calls, no cost). */

import { describe, expect, test } from "vitest";

import * as jl from "../src/index.js";

type Params = Record<string, unknown>;

class FakeMessages {
  calls: Params[] = [];
  counted: Params[] = [];
  constructor(
    readonly stopReason = "end_turn",
    readonly servedModel: string | null = null,
    readonly text: string[] = ["Hello", " there"],
  ) {}

  async create(params: Params) {
    this.calls.push(params);
    return {
      id: "msg_1",
      content: [
        { type: "thinking", thinking: "", signature: "s" },
        ...this.text.map((text) => ({ type: "text", text })),
      ],
      stop_reason: this.stopReason,
      model: this.servedModel ?? params.model,
      usage: { input_tokens: 10, output_tokens: 3 },
    };
  }

  async countTokens(params: Params) {
    this.counted.push(params);
    return { input_tokens: 1_234 };
  }
}

function fakeClient(stopReason = "end_turn") {
  const plain = new FakeMessages(stopReason);
  const beta = new FakeMessages(stopReason);
  return { client: { messages: plain, beta: { messages: beta } }, plain, beta };
}

describe("the Anthropic adapter", () => {
  test("Opus uses server-side fallbacks by default", async () => {
    const { client, plain, beta } = fakeClient();
    const claude = jl.models.anthropic(client);
    const result = await jl.start(
      async (run) => run.reveal(await run.llm(claude, [jl.system("Be brief."), jl.user("Hi")])),
      { runId: "r", journal: jl.journal.memory() },
    );
    expect(result.status, String(result.error)).toBe("completed");
    expect(result.value!.text).toBe("Hello there");
    expect(result.value!.usage).toEqual({ input_tokens: 10, output_tokens: 3 });
    expect(plain.calls).toEqual([]);
    const call = beta.calls[0]!;
    expect(call.model).toBe("claude-opus-5-5");
    expect(call.system).toBe("Be brief.");
    expect(call.messages).toEqual([{ role: "user", content: "Hi" }]);
    expect(call.betas).toEqual(["server-side-fallback-2026-07-01"]);
    expect(call.fallbacks).toBe("default");
  });

  test("fallbacks can be turned off", async () => {
    const { client, plain, beta } = fakeClient();
    const claude = jl.models.anthropic(client, { fallbacks: null, maxTokens: 500 });
    await jl.start(
      async (run) => {
        await run.llm(claude, [jl.user("Hi")]);
      },
      { journal: jl.journal.memory() },
    );
    expect(beta.calls).toEqual([]);
    expect(plain.calls[0]!.max_tokens).toBe(500);
    expect("fallbacks" in plain.calls[0]!).toBe(false);
  });

  test("models without fallback support never send them", async () => {
    const { client, plain } = fakeClient();
    const claude = jl.models.anthropic(client, { model: "claude-haiku-5-5" });
    await jl.start(
      async (run) => {
        await run.llm(claude, [jl.user("Hi")]);
      },
      { journal: jl.journal.memory() },
    );
    expect(plain.calls.length).toBe(1);
  });

  test("a refusal is recorded as a failed effect", async () => {
    const { client } = fakeClient("refusal");
    const claude = jl.models.anthropic(client);
    const result = await jl.start(
      async (run) => {
        await run.llm(claude, [jl.user("Hi")]);
      },
      { journal: jl.journal.memory() },
    );
    expect(result.status).toBe("failed");
    expect(result.error).toBeInstanceOf(jl.EffectFailed);
    expect((result.error as jl.EffectFailed).errorType).toBe("ModelRefused");
    expect((result.error as jl.EffectFailed).cause).toBeInstanceOf(jl.models.ModelRefused);
  });

  // -------------------------------------------------------------- M2: costs

  test("spend is priced from reported usage", async () => {
    const { client } = fakeClient();
    const claude = jl.models.anthropic(client, { fallbacks: null });
    const result = await jl.start(
      async (run) => {
        await run.llm(claude, [jl.user("Hi")]);
      },
      { journal: jl.journal.memory(), budget: { usd: 1.0 } },
    );
    // 10 input × $4 + 3 output × $20 per MTok = 100 micro-dollars.
    expect(result.spent).toEqual({ usd: 0.0001, inputTokens: 10, outputTokens: 3, steps: 1 });
  });

  test("a fallback answer is priced at the model that served it", async () => {
    const messages = new FakeMessages();
    const beta = new FakeMessages("end_turn", "claude-opus-4-8");
    const claude = jl.models.anthropic({ messages, beta: { messages: beta } }); // fallbacks on
    const result = await jl.start(
      async (run) => {
        await run.llm(claude, [jl.user("Hi")]);
      },
      { journal: jl.journal.memory(), budget: { usd: 1.0 } },
    );
    // Opus 4.8 rates: 10 × $5 + 3 × $25 = 125 micro-dollars.
    expect(result.spent.usd).toBe(0.000125);
  });

  test.each([
    [null, 1_234],
    ["default", Math.trunc(1_234 * 1.35) + 1],
  ])("exact token counting tightens the bound (fallbacks %s)", async (fallbacks, expected) => {
    const { client, plain } = fakeClient();
    const claude = jl.models.anthropic(client, { fallbacks, countTokens: true });
    const journal = jl.journal.memory();
    await jl.start(
      async (run) => {
        await run.llm(claude, [jl.system("Be brief."), jl.user("Hi")]);
      },
      { runId: "r", journal, budget: { usd: 1.0 } },
    );
    expect(plain.counted[0]).toEqual({
      model: "claude-opus-5-5",
      messages: [{ role: "user", content: "Hi" }],
      system: "Be brief.",
    });
    const intent = journal.entries("r").find((e) => e.kind === "intent")!;
    expect((intent.cost_bound as { input_tokens: number }).input_tokens).toBe(expected);
  });

  // -------------------------------------------------------------- M3: structured output

  test("typed output uses structured outputs and validates", async () => {
    const plain = new FakeMessages("end_turn", null, ['{"category": "refund"}']);
    const claude = jl.models.anthropic(
      { messages: plain, beta: { messages: new FakeMessages() } },
      { fallbacks: null },
    );
    const schema = {
      type: "object",
      properties: { category: { enum: ["refund", "other"] } },
      required: ["category"],
    };
    const result = await jl.start(
      async (run) => {
        const triage = await run.llm<{ category: string }>(claude, [jl.user("My order broke")], {
          output: schema,
        });
        return run.reveal(triage.category);
      },
      { journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("refund");
    const format = (plain.calls[0]!.output_config as { format: { type: string; schema: Params } }).format;
    expect(format.type).toBe("json_schema");
    expect(format.schema.additionalProperties).toBe(false);
  });
});
