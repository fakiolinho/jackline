import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { describe, expect, test } from "vitest";

import * as jl from "../src/index.js";

function traceFile(): string {
  const dir = mkdtempSync(join(tmpdir(), "jackline-integrations-"));
  const file = join(dir, "traces.jsonl");
  jl.telemetry.configure(file);
  return file;
}

function readSpans(file: string): Record<string, unknown>[] {
  return readFileSync(file, "utf8")
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line) as Record<string, unknown>);
}

describe("integrations", () => {
  test("instruments OpenAI clients idempotently with LLM spans", async () => {
    const file = traceFile();
    const calls: unknown[] = [];
    const completions = {
      async create(options: Record<string, unknown>): Promise<Record<string, unknown>> {
        calls.push(options);
        return {
          model: options.model,
          choices: [{ message: { content: "hello" }, finish_reason: "stop" }],
          usage: {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            input_tokens_details: { cached_tokens: 4 },
          },
        };
      },
    };
    const client = { chat: { completions } };
    expect(jl.integrations.instrumentClient(client)).toBe(client);
    jl.integrations.instrumentOpenAI(client);
    const root = await jl.telemetry.span("root", { kind: "CHAIN" }, async () => {
      return client.chat.completions.create({ model: "gpt-ts", messages: [{ role: "user", content: "hi" }] });
    });
    expect(root).toBeDefined();
    expect(calls).toHaveLength(1);
    const spans = readSpans(file);
    const spanRoot = spans.find((s) => s.name === "root");
    const llm = spans.find((s) => s.kind === "LLM");
    expect(spanRoot).toBeDefined();
    expect(llm).toBeDefined();
    expect(llm!.trace_id).toBe(spanRoot!.trace_id);
    expect(llm!.parent_span_id).toBe(spanRoot!.span_id);
    expect(llm!.name).toBe("llm:openai:gpt-ts");
    expect(llm!.input).toEqual({
      model: "gpt-ts",
      messages: [{ role: "user", content: "hi" }],
      "jackline.provider": "openai",
      "jackline.instrumented": "client",
    });
    expect((llm!.output as Record<string, unknown>).text).toBe("hello");
    const attrs = llm!.attributes as Record<string, unknown>;
    expect(attrs["llm.system"]).toBe("openai");
    expect(attrs["llm.model_name"]).toBe("gpt-ts");
    expect(attrs["llm.token_count.prompt"]).toBe(10);
    expect(attrs["llm.token_count.completion"]).toBe(5);
    expect(attrs["llm.token_count.total"]).toBe(15);
    expect(attrs["llm.token_count.prompt_details.cache_read"]).toBe(4);
    jl.telemetry.reset();
  });

  test("instruments Anthropic clients and records errors", async () => {
    const file = traceFile();
    const client = {
      messages: {
        async create(options: { model: string }): Promise<Record<string, unknown>> {
          if (options.model === "boom") throw new Error("upstream down");
          return {
            model: options.model,
            content: [{ type: "text", text: "hi from claude" }],
            stop_reason: "end_turn",
            usage: { input_tokens: 7, output_tokens: 3 },
          };
        },
      },
    };
    jl.integrations.instrumentAnthropic(client);
    await client.messages.create({ model: "claude-ts" });
    await expect(client.messages.create({ model: "boom" })).rejects.toThrow("upstream down");
    const spans = readSpans(file);
    const ok = spans.find((s) => s.name === "llm:anthropic:claude-ts");
    expect((ok!.output as Record<string, unknown>).text).toBe("hi from claude");
    expect((ok!.attributes as Record<string, unknown>)["llm.system"]).toBe("anthropic");
    const err = spans.find((s) => s.name === "llm:anthropic:boom");
    expect(err!.status).toBe("ERROR");
    expect(String(err!.error)).toContain("upstream down");
    jl.telemetry.reset();
  });

  test("instruments MCP sessions, vector stores and traced functions", async () => {
    const file = traceFile();
    const session = {
      calls: [] as unknown[],
      async callTool(name: string, args: Record<string, unknown>) {
        this.calls.push([name, args]);
        return { content: [{ text: `${name}:${JSON.stringify(args)}` }] };
      },
    };
    jl.integrations.instrumentMcp(session, { name: "docs" });
    await session.callTool("search", { q: "beds" });
    const store = {
      async similaritySearch(query: string, k = 4) {
        return [{ pageContent: "bed", metadata: { query, k } }];
      },
    };
    jl.integrations.instrumentVectorStore(store, { name: "catalog" });
    const docs = await store.similaritySearch("bed", 2);
    expect(docs[0]!.pageContent).toBe("bed");
    const custom = jl.integrations.traced("custom.step", "CHAIN", async (value: string) => value.toUpperCase());
    expect(await custom("x")).toBe("X");
    const spans = readSpans(file);
    const tool = spans.find((s) => s.kind === "TOOL");
    expect(tool!.name).toBe("tool:mcp:docs/search");
    expect((tool!.attributes as Record<string, unknown>)["tool.name"]).toBe("search");
    const retriever = spans.find((s) => s.kind === "RETRIEVER");
    expect(retriever!.name).toBe("retriever:catalog.similaritySearch");
    expect(retriever!.input).toEqual({ args: ["bed", 2] });
    expect((retriever!.output as Record<string, unknown>[])[0]!.page_content).toBeUndefined();
    expect((retriever!.output as { pageContent: string }[])[0]!.pageContent).toBe("bed");
    const step = spans.find((s) => s.name === "custom.step");
    expect(step!.output).toBe("X");
    jl.telemetry.reset();
  });

  test("instrumentClient rejects unknown objects", () => {
    expect(() => jl.integrations.instrumentClient({})).toThrow(/query\/similaritySearch/);
  });
});
