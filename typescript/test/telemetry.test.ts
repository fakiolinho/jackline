import { mkdtempSync, readFileSync, statSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { describe, expect, test } from "vitest";

import * as jl from "../src/index.js";

describe("telemetry", () => {
  test("records a run, tool and custom span tree", async () => {
    const dir = mkdtempSync(join(tmpdir(), "jackline-trace-"));
    const file = join(dir, "traces.jsonl");
    jl.telemetry.configure(file);

    const lookup = jl.tool({ name: "lookupSku", effect: "read_only" }, async ({ sku }: { sku: string }) => ({
      sku,
      name: "bed",
    }));
    const result = await jl.start(
      async (run, query: string) => {
        await jl.telemetry.span("retrieve", { kind: "RETRIEVER", input: { q: query } }, async (span) => {
          span.output = { documents: [{ id: "doc-1" }] };
        });
        const handle = await run.call(lookup, { sku: "AB-1" });
        return run.reveal(handle);
      },
      ["bed 150x200"],
      { journal: jl.journal.memory(), runId: "trace-run" },
    );
    expect(result.status, String(result.error)).toBe("completed");

    const spans = readFileSync(file, "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as Record<string, unknown>);
    const root = spans.find((s) => s.kind === "AGENT");
    const tool = spans.find((s) => s.kind === "TOOL");
    const retrieve = spans.find((s) => s.kind === "RETRIEVER");
    expect(root).toBeDefined();
    expect(tool).toBeDefined();
    expect(retrieve).toBeDefined();
    expect(root!.trace_id).toBe(tool!.trace_id);
    expect(root!.trace_id).toBe(retrieve!.trace_id);
    expect(root!.run_id).toBe("trace-run");
    expect(tool!.parent_span_id).toBe(root!.span_id);
    expect(retrieve!.parent_span_id).toBe(root!.span_id);
    expect(tool!.input).toEqual({ sku: "AB-1" });
    expect(tool!.output).toEqual({ sku: "AB-1", name: "bed" });
    expect(retrieve!.output).toEqual({ documents: [{ id: "doc-1" }] });
    expect((root!.attributes as Record<string, unknown>)["openinference.span.kind"]).toBe("AGENT");
    jl.telemetry.reset();
  });

  test("can omit payloads", async () => {
    const dir = mkdtempSync(join(tmpdir(), "jackline-trace-"));
    const file = join(dir, "traces.jsonl");
    jl.telemetry.configure(file, { capturePayloads: false });
    const tool = jl.tool({ name: "privateTool", effect: "read_only" }, async () => ({ secret: "x" }));
    const result = await jl.start(async (run) => run.reveal(await run.call(tool)), [], {
      journal: jl.journal.memory(),
      runId: "private-run",
    });
    expect(result.status, String(result.error)).toBe("completed");
    const spans = readFileSync(file, "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as Record<string, unknown>);
    expect(spans.every((s) => s.input === null && s.output === null)).toBe(true);
    jl.telemetry.reset();
  });
});

describe("telemetry OTLP export", () => {
  test("exports OTLP protobuf with headers and rich span attributes", async () => {
    const received: { path: string; headers: Record<string, unknown>; body: Buffer }[] = [];
    const server = createServer((req, res) => {
      const chunks: Buffer[] = [];
      req.on("data", (chunk: Buffer) => chunks.push(chunk));
      req.on("end", () => {
        received.push({ path: req.url ?? "", headers: req.headers, body: Buffer.concat(chunks) });
        res.writeHead(200);
        res.end();
      });
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const address = server.address();
    if (typeof address !== "object" || address === null) throw new Error("no server address");
    try {
      jl.telemetry.configure(undefined, {
        otlpEndpoint: `http://127.0.0.1:${address.port}`,
        otlpHeaders: { "x-project-name": "proj" },
      });
      const lookup = jl.tool({ name: "lookupSku", effect: "read_only" }, async ({ sku }: { sku: string }) => ({
        sku,
        name: "bed",
      }));
      const result = await jl.start(async (run) => run.reveal(await run.call(lookup, { sku: "AB-1" })), [], {
        journal: jl.journal.memory(),
        runId: "otlp-run",
      });
      expect(result.status, String(result.error)).toBe("completed");
      await jl.telemetry.flush();
      expect(received.length).toBeGreaterThan(0);
      expect(received[0]!.path).toBe("/v1/traces");
      expect(received[0]!.headers["content-type"]).toContain("application/x-protobuf");
      expect(received[0]!.headers["x-project-name"]).toBe("proj");
      const body = received[0]!.body.toString("latin1");
      expect(body).toContain("openinference.span.kind");
      expect(body).toContain("TOOL");
      expect(body).toContain("lookupSku");
      const tool = jl.telemetry.recent().find((s) => s.kind === "TOOL");
      expect(tool).toBeDefined();
      expect(tool!.attributes["input.value"]).toBeTypeOf("string");
      expect(tool!.attributes["output.value"]).toBeTypeOf("string");

      await jl.telemetry.span("llm", { kind: "LLM" }, async (span) => {
        jl.telemetry.enrichLlm(
          span,
          { model: "gpt-test", usage: { input_tokens: 100, cached_tokens: 40, output_tokens: 20 } },
          "openai:gpt-test",
        );
        expect(span.attributes["llm.system"]).toBe("openai");
        expect(span.attributes["llm.model_name"]).toBe("gpt-test");
        expect(span.attributes["llm.token_count.prompt"]).toBe(100);
        expect(span.attributes["llm.token_count.completion"]).toBe(20);
        expect(span.attributes["llm.token_count.total"]).toBe(120);
        expect(span.attributes["llm.token_count.prompt_details.cache_read"]).toBe(40);
      });
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()));
      jl.telemetry.reset();
    }
  });

  test("env-triggered tracing omits payloads and creates owner-only files", async () => {
    const dir = mkdtempSync(join(tmpdir(), "jackline-env-trace-"));
    const file = join(dir, "traces.jsonl");
    const savedFile = process.env.JACKLINE_TRACE_FILE;
    const savedPayloads = process.env.JACKLINE_TRACE_PAYLOADS;
    process.env.JACKLINE_TRACE_FILE = file;
    delete process.env.JACKLINE_TRACE_PAYLOADS;
    jl.telemetry.reset();
    try {
      const tool = jl.tool({ name: "privateEnvTool", effect: "read_only" }, async () => ({ secret: "x" }));
      const result = await jl.start(async (run) => run.reveal(await run.call(tool)), [], {
        journal: jl.journal.memory(),
        runId: "env-trace-run",
      });
      expect(result.status, String(result.error)).toBe("completed");
      const spans = readFileSync(file, "utf8")
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line) as Record<string, unknown>);
      expect(spans.length).toBeGreaterThan(0);
      expect(spans.every((s) => s.input === null && s.output === null)).toBe(true);
      if (process.platform !== "win32") {
        expect(statSync(file).mode & 0o777).toBe(0o600);
      }
    } finally {
      jl.telemetry.reset();
      if (savedFile === undefined) delete process.env.JACKLINE_TRACE_FILE;
      else process.env.JACKLINE_TRACE_FILE = savedFile;
      if (savedPayloads === undefined) delete process.env.JACKLINE_TRACE_PAYLOADS;
      else process.env.JACKLINE_TRACE_PAYLOADS = savedPayloads;
    }
  });
});
