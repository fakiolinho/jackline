/**
 * M4: approvals bound to the exact call, pausing, crash-safe resume, in-doubt
 * calls, code versions. Crashes are real: the agent runs in a child Node
 * process that exits mid-payment, and this process resumes it.
 */

import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

import { beforeEach, describe, expect, test } from "vitest";

import * as jl from "../src/index.js";
import {
  POLICY,
  emailAgent,
  parallelPayer,
  pay,
  payAll,
  payOneUnreconciled,
  payments,
  readEmail,
  setBankDir,
  subRunPayer,
  v2,
} from "./fixtures/payments.js";
import { tmpDir } from "./helpers.js";

const CHILD = fileURLToPath(new URL("./fixtures/child.ts", import.meta.url));

let dir: string;
let db: string;

beforeEach(() => {
  dir = tmpDir();
  db = `${dir}/runs.db`;
  setBankDir(dir);
});

/** Run an agent in a child process. Returns its exit code and printed result. */
function child(agent: string, options: Record<string, unknown> = {}, crash?: "before" | "after") {
  const proc = spawnSync(process.execPath, ["--import", "tsx", CHILD, agent, dir, db, "r", JSON.stringify(options)], {
    env: { ...process.env, CRASH: crash ?? "" },
    encoding: "utf8",
  });
  return {
    code: proc.status,
    out: proc.stdout ? (JSON.parse(proc.stdout || "null") as unknown) : null,
    err: proc.stderr,
  };
}

const paid = () => Object.values(payments()).sort((a, b) => a - b);

// ---------------------------------------------------------------- crash-safe resume

describe("crash-safe resume", () => {
  test("a crash mid-payment never pays twice", async () => {
    const crashed = child("payAll", { budget: { usd: 1.0 } }, "after"); // dies right after the bank charges invoice 1
    expect(crashed.code, crashed.err).toBe(1);
    expect(paid()).toEqual([30]);
    const tail = jl.journal.entries("r", { journal: db }).at(-1)!;
    expect([tail.kind, tail.target]).toEqual(["intent", "pay"]);

    const result = await jl.resume(payAll, "r", { journal: db });
    expect(result.status, String(result.error)).toBe("completed");
    // Three invoices, three payments: the crashed one was reconciled, not repeated.
    expect(paid()).toEqual([12.5, 30, 45]);
    expect(result.value!.map((r) => r.paid)).toEqual([30, 45, 12.5]);
    // The budget survived the crash: three payments at $0.10 each.
    expect(result.spent.usd).toBeCloseTo(0.3, 10);
    const kinds = jl.journal.entries("r", { journal: db }).map((e) => e.kind);
    expect(kinds).toContain("resumed");
    expect(kinds).toContain("in_doubt_resolved");
  });

  test("a payment that never reached the bank is made once", async () => {
    const crashed = child("payAll", {}, "before");
    expect(crashed.code, crashed.err).toBe(1);
    expect(paid()).toEqual([]);
    const result = await jl.resume(payAll, "r", { journal: db });
    expect(result.status, String(result.error)).toBe("completed");
    expect(paid()).toEqual([12.5, 30, 45]);
  });

  test("without reconcile the run stops for a person", async () => {
    expect(child("payOneUnreconciled", {}, "after").code).toBe(1);

    const stopped = await jl.resume(payOneUnreconciled, "r", { journal: db });
    expect(stopped.status).toBe("in_doubt");
    const [doubt] = stopped.inDoubt;
    expect(doubt!.target).toBe("pay_unreconciled");
    expect(doubt!.args).toEqual({ invoice: 1, amount: 30.5 });

    // A person checks the bank, sees the payment, and records it.
    jl.resolve("r", doubt!.identity, { committed: true, value: { paid: 30.5 }, by: "ops@corp.com", journal: db });
    const done = await jl.resume(payOneUnreconciled, "r", { journal: db });
    expect(done.value, String(done.error)).toEqual({ paid: 30.5 });
    expect(paid()).toEqual([30.5]);
  });

  test("a crashed run replays offline afterwards", async () => {
    child("payAll", {}, "after");
    const live = await jl.resume(payAll, "r", { journal: db });
    const before = payments();
    const replayed = await jl.replay(payAll, "r", { journal: db });
    expect(replayed.value).toEqual(live.value);
    expect(payments()).toEqual(before);
  });

  test("finished runs can't be resumed", async () => {
    expect(child("payAll").code).toBe(0);
    await expect(jl.resume(payAll, "r", { journal: db })).rejects.toThrow(jl.RunFinished);
  });

  test("resuming with changed code", async () => {
    expect(child("v1", { codeVersion: "v1" }, "before").code).toBe(1);
    await expect(jl.resume(v2, "r", { journal: db, codeVersion: "v2" })).rejects.toThrow(jl.CodeChanged);
    const result = await jl.resume(v2, "r", { journal: db, codeVersion: "v2", allowCodeChange: true });
    expect(result.status, String(result.error)).toBe("completed");
    expect(result.mismatches.length).toBe(1);
    expect(result.mismatches[0]).toContain("pay");
    expect(paid()).toEqual([31]);
  });

  test("a crash inside a sub-run resumes without paying twice", async () => {
    expect(child("subRunPayer", { budget: { usd: 1.0 } }, "after").code).toBe(1);
    const result = await jl.resume(subRunPayer, "r", { journal: db });
    expect(result.status, String(result.error)).toBe("completed");
    expect(paid()).toEqual([12.5, 30, 45]);
    expect(result.value!.childSpent).toBeCloseTo(0.3, 10);
    expect(result.value!.left).toBeCloseTo(0.7, 10);
  });

  test("a crash in a parallel branch resumes without paying twice", async () => {
    // Whichever branch pays first dies after the bank charges.
    expect(child("parallelPayer", {}, "after").code).toBe(1);
    expect(paid().length).toBe(1);
    const result = await jl.resume(parallelPayer, "r", { journal: db });
    expect(result.status, String(result.error)).toBe("completed");
    expect(result.value).toEqual([10.5, 20.5, 30.5]);
    expect(paid()).toEqual([10.5, 20.5, 30.5]);
  });
});

// ---------------------------------------------------------------- approvals

describe("approvals", () => {
  test("an approver sees the real call and its sources", async () => {
    const seen: jl.ApprovalRequest[] = [];
    const result = await jl.start(emailAgent, {
      policy: POLICY,
      approver: (req) => {
        seen.push(req);
        return jl.approve({ by: "alice" });
      },
      journal: jl.journal.memory(),
    });
    expect(result.status, String(result.error)).toBe("completed");
    expect(result.value).toMatchObject({ paid: 45 });
    const [req] = seen;
    expect(req!.tool).toBe("pay");
    expect(req!.args).toEqual({ invoice: 2, amount: 45 });
    expect(req!.summary).toContain("read_email@root#0");
    expect(req!.summary).toContain("untrusted context");
    expect(req!.callLabel.integrity).toBe("untrusted");
    expect(req!.expiresAt).toBeGreaterThan(Date.now());
  });

  test("a denial is a refusal", async () => {
    const result = await jl.start(emailAgent, {
      policy: POLICY,
      approver: jl.approvals.always(jl.deny({ reason: "not today", by: "bob" })),
      journal: jl.journal.memory(),
    });
    expect(result.error).toBeInstanceOf(jl.ApprovalDenied);
    expect(String(result.error)).toContain("bob");
    expect(payments()).toEqual({});
  });

  test("a run pauses for a human and resumes with the decision in another process", async () => {
    const paused = child("emailAgent", { pause: true });
    expect(paused.code, paused.err).toBe(0);
    const out = paused.out as { status: string; pending: jl.ApprovalRequest[] };
    expect(out.status).toBe("paused");
    expect(payments()).toEqual({});
    const [req] = out.pending;

    // Later, in this process, a human approves in a web UI.
    const done = await jl.resume(emailAgent, "r", {
      journal: db,
      approvals: { [req!.id]: jl.approve({ by: "alice" }) },
    });
    expect(done.status, String(done.error)).toBe("completed");
    expect(paid()).toEqual([45]);
    const kinds = jl.journal.entries("r", { journal: db }).map((e) => e.kind);
    expect(kinds.filter((k) => k === "approval_requested").length).toBe(1);
    expect(kinds.filter((k) => k === "approval_decided").length).toBe(1);
  });

  test("an approval never carries over to a changed call", async () => {
    const paused = await jl.start(emailAgent, {
      runId: "r",
      policy: POLICY,
      approver: jl.approvals.pause(),
      journal: db,
    });
    const [req] = paused.pending;

    const changed = async (run: jl.Run) => {
      const email = await run.call(readEmail);
      if (run.reveal(email).includes("pay")) {
        return run.reveal(await run.call(pay, { invoice: 2, amount: 4500.0 })); // not what the human saw
      }
      return {};
    };
    const again = await jl.resume(changed, "r", {
      journal: db,
      approvals: { [req!.id]: jl.approve({ by: "alice" }) },
      allowCodeChange: true,
    });
    expect(again.status).toBe("paused");
    expect(payments()).toEqual({});
    expect(again.pending[0]!.args.amount).toBe(4500);
  });

  test("agent code can't swallow a pause", async () => {
    const result = await jl.start(
      async (run: jl.Run) => {
        try {
          return await emailAgent(run);
        } catch {
          return "carried on";
        }
      },
      { policy: POLICY, approver: jl.approvals.pause(), journal: jl.journal.memory() },
    );
    expect(result.status).toBe("paused");
    expect(result.pending.length).toBe(1);
  });

  test("the agent can require approval itself", async () => {
    const asked: string[] = [];
    const result = await jl.start(
      async (run) => {
        const cap = run.grant(pay).requiringApproval();
        return run.reveal(await run.call(cap, { invoice: 3, amount: 12.5 }));
      },
      {
        approver: (req) => {
          asked.push(req.tool);
          return jl.approve();
        },
        journal: jl.journal.memory(),
      },
    );
    expect(result.status, String(result.error)).toBe("completed");
    expect(asked).toEqual(["pay"]);
  });

  test("approvals are limited", async () => {
    const result = await jl.start(
      async (run) => {
        const cap = run.grant(pay).requiringApproval();
        await run.call(cap, { invoice: 1, amount: 1.0 });
        await expect(run.call(cap, { invoice: 2, amount: 1.0 })).rejects.toThrow(/approvals/);
        return "ok";
      },
      { approver: jl.approvals.always(jl.approve()), budget: { approvals: 1 }, journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("ok");
  });

  test("without an approver, approval rules refuse", async () => {
    const result = await jl.start(emailAgent, { policy: POLICY, journal: jl.journal.memory() });
    expect(result.error).toBeInstanceOf(jl.ApprovalRequired);
  });

  test("an approver with an async decision", async () => {
    const journal = jl.journal.memory();
    const result = await jl.start(emailAgent, {
      policy: POLICY,
      approver: async () => {
        await new Promise((r) => setTimeout(r, 5));
        return jl.approve({ by: "carol" });
      },
      journal,
    });
    expect(result.status, String(result.error)).toBe("completed");
    const decided = journal.entries(result.runId).find((e) => e.kind === "approval_decided")!;
    expect(JSON.stringify(decided)).toContain("carol");
  });
});
