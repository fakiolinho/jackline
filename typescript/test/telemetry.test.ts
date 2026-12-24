import { mkdtempSync, readFileSync } from "node:fs";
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
