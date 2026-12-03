/**
 * The journal format is shared: the Python `jackline` CLI (and the container
 * image built from it) inspects journals written from TypeScript.
 *
 * Needs the CLI: set JACKLINE_CLI, or build the Python package into the
 * repository's .venv. Skipped when neither is there.
 */

import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

import { describe, expect, test } from "vitest";

import * as jl from "../src/index.js";
import { tmpJournal } from "./helpers.js";

const CLI = process.env.JACKLINE_CLI ?? fileURLToPath(new URL("../../.venv/bin/jackline", import.meta.url));

function cli(...args: string[]) {
  return spawnSync(CLI, args, { encoding: "utf8" });
}

const lookup = jl.tool({ name: "lookup", effect: "read_only" }, ({ order_id }: { order_id: string }) => ({
  id: order_id,
  total: 42.5,
}));
const refund = jl.tool(
  { name: "refund", effect: "irreversible", cost: 0.01 },
  ({ order_id, amount }: { order_id: string; amount: number }) => `refunded ${amount} on ${order_id}`,
);

async function record(db: string) {
  const model = jl.mock.model(["Refund it."], { priceAs: "claude-opus-5-5" });
  await jl.start(
    async (run, orderId: string) => {
      const order = await run.call(lookup, { order_id: orderId });
      await run.llm(model, [jl.user(order)]);
      return run.reveal(await run.call(refund, { order_id: orderId, amount: order.total }));
    },
    ["1042"],
    { runId: "r1", journal: db, budget: { usd: 1.0 } },
  );
  await jl.start(
    async (run) => {
      await run.call(lookup, { order_id: "1" });
      run.reveal(await run.call(lookup, { order_id: "2" }));
      await run.call(refund, { order_id: "1", amount: 1.0 });
    },
    { runId: "r2", journal: db, policy: new jl.Policy([jl.requiresTrusted("refund")]) },
  );
}

describe.skipIf(!existsSync(CLI))("the Python CLI reads TypeScript journals", () => {
  test("runs, show and explain", async () => {
    const db = tmpJournal();
    await record(db);

    const runs = cli("--journal", db, "--json", "runs");
    expect(runs.status, runs.stderr).toBe(0);
    const listed = JSON.parse(runs.stdout) as { run_id: string; status: string; refusals: number }[];
    expect(Object.fromEntries(listed.map((r) => [r.run_id, r.status]))).toEqual({ r1: "completed", r2: "failed" });
    expect(listed.find((r) => r.run_id === "r2")!.refusals).toBe(1);

    const show = cli("--journal", db, "show", "r1");
    expect(show.status, show.stderr).toBe(0);
    expect(show.stdout).toContain("refund");

    const refused = cli("--journal", db, "show", "r2");
    expect(refused.stdout).toContain("REFUSED refund [policy]");

    const explain = cli("--journal", db, "explain", "r2", "root#2");
    expect(explain.status, explain.stderr).toBe(0);
    expect(explain.stdout).toContain("untrusted context");
    expect(explain.stdout).toContain("lookup@root#1");
  });

  test("a tampered TypeScript journal fails in the CLI too", async () => {
    const db = tmpJournal();
    await record(db);
    const { sqlExec } = await import("./helpers.js");
    await sqlExec(db, "UPDATE entries SET body = replace(body, '1042', '9999') WHERE kind = 'result'");
    const show = cli("--journal", db, "show", "r1");
    expect(show.status).not.toBe(0);
    expect(show.stdout + show.stderr).toMatch(/damaged or was edited/);
  });
});
