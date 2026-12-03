/**
 * The Anthropic adapter with the real @anthropic-ai/sdk client, whose HTTP
 * calls go to a fake `fetch`: the requests the SDK would send, with no network.
 */

import Anthropic from "@anthropic-ai/sdk";
import { describe, expect, test } from "vitest";

import * as jl from "../src/index.js";

function fakeApi(stopReason = "end_turn") {
  const requests: { url: string; headers: Headers; body: Record<string, unknown> }[] = [];
  const fetch = async (url: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const body = JSON.parse(typeof init?.body === "string" ? init.body : "{}") as Record<string, unknown>;
    requests.push({
      url: url instanceof Request ? url.url : url.toString(),
      headers: new Headers(init?.headers),
      body,
    });
    const message = {
      id: "msg_1",
      type: "message",
      role: "assistant",
      model: body.model,
      content: [{ type: "text", text: "Hello there", citations: null }],
      stop_reason: stopReason,
      stop_sequence: null,
      usage: { input_tokens: 10, output_tokens: 3, cache_creation_input_tokens: null, cache_read_input_tokens: null },
    };
    return new Response(JSON.stringify(message), { status: 200, headers: { "content-type": "application/json" } });
  };
  const client = new Anthropic({ apiKey: "test-key", fetch, maxRetries: 0 });
  return { client, requests };
}

describe("the Anthropic adapter with the real SDK", () => {
  test("fallbacks go to the beta endpoint with the beta header", async () => {
    const { client, requests } = fakeApi();
    const claude = jl.models.anthropic(client);
    const result = await jl.start(
      async (run) => run.reveal(await run.llm(claude, [jl.system("Be brief."), jl.user("Hi")])),
      { journal: jl.journal.memory(), budget: { usd: 1.0 } },
    );
    expect(result.status, String(result.error)).toBe("completed");
    expect(result.value!.text).toBe("Hello there");
    const [req] = requests;
    expect(req!.url).toContain("/v1/messages");
    expect(req!.headers.get("anthropic-beta")).toContain("server-side-fallback-2026-07-01");
    expect(req!.body).toMatchObject({ model: "claude-opus-5-5", system: "Be brief.", fallbacks: "default" });
    expect(req!.body.betas).toBeUndefined();
    expect(result.spent.usd).toBe(0.0001);
  });

  test("without fallbacks, the plain endpoint", async () => {
    const { client, requests } = fakeApi();
    const claude = jl.models.anthropic(client, { fallbacks: null, maxTokens: 500 });
    await jl.start(
      async (run) => {
        await run.llm(claude, [jl.user("Hi")]);
      },
      { journal: jl.journal.memory() },
    );
    expect(requests[0]!.headers.get("anthropic-beta")).toBeNull();
    expect(requests[0]!.body).toEqual({
      model: "claude-opus-5-5",
      max_tokens: 500,
      messages: [{ role: "user", content: "Hi" }],
    });
  });

  test("a refusal fails the call", async () => {
    const { client } = fakeApi("refusal");
    const result = await jl.start(
      async (run) => {
        await run.llm(jl.models.anthropic(client), [jl.user("Hi")]);
      },
      { journal: jl.journal.memory() },
    );
    expect((result.error as jl.EffectFailed).errorType).toBe("ModelRefused");
  });
});
