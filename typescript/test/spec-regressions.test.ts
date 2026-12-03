/**
 * The regressions in tests/test_spec_regressions.py, as seen from TypeScript.
 * The fixes live in the shared kernel; these check the TS host gets them.
 * Crashes are real: the agent runs in a child Node process that exits.
 */

import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

import { beforeEach, describe, expect, test } from "vitest";

import * as jl from "../src/index.js";
import {
  POLICY,
  charge,
  chargeAll,
  chargeUnreconciled,
  charges,
  clearCharges,
  emailAgent,
  payments,
  readInbox,
  setBankDir,
  subRunTaint,
} from "./fixtures/payments.js";
import { sleep, tmpDir } from "./helpers.js";

const CHILD = fileURLToPath(new URL("./fixtures/child.ts", import.meta.url));

let dir: string;
let db: string;

beforeEach(() => {
  dir = tmpDir();
  db = `${dir}/runs.db`;
  setBankDir(dir);
});

function child(agent: string, options: Record<string, unknown> = {}, crash?: "after") {
  const proc = spawnSync(process.execPath, ["--import", "tsx", CHILD, agent, dir, db, "r", JSON.stringify(options)], {
    env: { ...process.env, CRASH: crash ?? "" },
    encoding: "utf8",
  });
  return proc.status;
}

describe("allowCodeChange never re-runs an irreversible call (G8, G9)", () => {
  test("a changed call never repeats a completed irreversible one", async () => {
    expect(child("chargeOneThenDie", { codeVersion: "v1" })).toBe(1);
    expect(charges().length).toBe(1);
    await expect(
      jl.resume(chargeAll(charge, 1.2), "r", { journal: db, codeVersion: "v2", allowCodeChange: true }),
    ).rejects.toThrow(/irreversible/);
    expect(charges().length).toBe(1); // not charged again at the new amount
  });

  test("a changed in-doubt irreversible call asks reconcile", async () => {
    expect(child("chargeAll", { codeVersion: "v1" }, "after")).toBe(1);
    expect(charges().length).toBe(1);
    await expect(
      jl.resume(chargeAll(charge, 1.2), "r", { journal: db, codeVersion: "v2", allowCodeChange: true }),
    ).rejects.toThrow(jl.Divergence);
    expect(charges().length).toBe(1);
    expect(jl.journal.entries("r", { journal: db }).map((e) => e.kind)).toContain("in_doubt_resolved");
  });

  test("a changed in-doubt call without reconcile stops for a person", async () => {
    expect(child("chargeAllUnreconciled", { codeVersion: "v1" }, "after")).toBe(1);
    const changed = chargeAll(chargeUnreconciled, 1.2);
    const options = { journal: db, codeVersion: "v2", allowCodeChange: true };
    const stopped = await jl.resume(changed, "r", options);
    expect(stopped.status).toBe("in_doubt");
    expect(stopped.inDoubt[0]!.args).toEqual({ invoice: 1, amount: 30 }); // the recorded call, not the new one
    expect(charges().length).toBe(1);

    // A person checks the bank: it never went through. Now the changed call may run.
    clearCharges();
    jl.resolve("r", stopped.inDoubt[0]!.identity, { committed: false, by: "ops", journal: db });
    const done = await jl.resume(changed, "r", options);
    expect(done.status, String(done.error)).toBe("completed");
    expect(charges().map(([, a]) => a)).toEqual([36, 54]);
  });
});

describe("reveals in a sub-run taint the parent (G4)", () => {
  test("a reveal inside a sub-run taints the parent", async () => {
    const TRANSFERS: string[] = [];
    const transfer = jl.tool({ name: "transfer", effect: "irreversible" }, ({ to }: { to: string }) => {
      TRANSFERS.push(to);
      return "ok";
    });
    const result = await jl.start(
      async (run) => {
        const text = await run.spawn({ steps: 5 }, { grants: [run.grant(readInbox)] }, async (reader) =>
          reader.reveal(await reader.call(readInbox)),
        );
        expect(run.contextLabel.integrity).toBe("untrusted");
        if (text.includes("transfer")) {
          // the parent's code is steered by what the child read
          await expect(run.call(transfer, { to: "attacker" })).rejects.toThrow(jl.PolicyViolation);
        }
        return "ok";
      },
      { policy: new jl.Policy([jl.requiresTrusted("transfer")]), journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("ok");
    expect(TRANSFERS).toEqual([]);
  });

  test("a sub-run taint survives resume", async () => {
    expect(child("subRunTaint", {}, "after")).toBe(1);
    jl.resolve("r", "root#2", { committed: true, value: { paid: 1.0 }, journal: db });
    const done = await jl.resume(subRunTaint, "r", { journal: db });
    expect(done.value, String(done.error)).toBe("untrusted");
    expect((await jl.replay(subRunTaint, "r", { journal: db })).value).toBe("untrusted");
  });
});

describe("approval expiry holds on resume (G5)", () => {
  const paused = (approvalTtlSeconds: number) =>
    jl.start(emailAgent, {
      runId: "r",
      policy: POLICY,
      approver: jl.approvals.pause(),
      budget: { approvalTtlSeconds },
      journal: db,
    });

  test("a decision supplied after expiry is refused on resume", async () => {
    const [req] = (await paused(0.05)).pending;
    await sleep(100);
    const late = await jl.resume(emailAgent, "r", {
      journal: db,
      approvals: { [req!.id]: jl.approve({ by: "alice" }) },
    });
    expect(late.status).toBe("failed");
    expect(late.error).toBeInstanceOf(jl.ApprovalExpired);
    expect(payments()).toEqual({});
  });

  test("a decision supplied in time still applies", async () => {
    const [req] = (await paused(60)).pending;
    const done = await jl.resume(emailAgent, "r", {
      journal: db,
      approvals: { [req!.id]: jl.approve({ by: "alice" }) },
    });
    expect(done.status, String(done.error)).toBe("completed");
    expect(Object.values(payments())).toEqual([45]);
  });

  test("an expired request with no decision is asked again", async () => {
    await paused(0.05);
    await sleep(100);
    // The new request has the same 50 ms lifetime, so compare against the time
    // before the resume: on a slow runner it can expire again before we look.
    const before = Date.now();
    const again = await jl.resume(emailAgent, "r", { journal: db, approver: jl.approvals.pause() });
    expect(again.status).toBe("paused");
    expect(again.pending[0]!.expiresAt).toBeGreaterThan(before);
  });
});

describe("deadlines", () => {
  test("a call cut off at the deadline tells the model it is out of time", async () => {
    const slow = jl.tool({ name: "slow", effect: "read_only" }, async () => {
      await sleep(5_000);
      return "done";
    });
    const agent = async (run: jl.Run) => {
      try {
        await run.call(slow);
      } catch (err) {
        if (err instanceof jl.DeadlineExceeded) return err.modelMessage;
        throw err;
      }
      return "not cut off";
    };
    const live = await jl.start(agent, { runId: "r", budget: { seconds: 0.05 }, journal: db });
    expect(live.value, String(live.error)).toContain("out of time");
    expect((await jl.replay(agent, "r", { journal: db })).value).toBe(live.value);
  });
});

describe("resume", () => {
  test("effect IDs continue after resume", async () => {
    expect(child("chargeAll", {}, "after")).toBe(1);
    const done = await jl.resume(chargeAll(charge, 1.0), "r", { journal: db });
    expect(done.status, String(done.error)).toBe("completed");
    const ids = jl.journal
      .entries("r", { journal: db })
      .filter((e) => e.kind === "intent")
      .map((e) => e.effect_id);
    expect(ids.length).toBe(3);
    expect(new Set(ids).size).toBe(3);
  });
});

describe("messages", () => {
  test("messages are current", async () => {
    const result = await jl.start(emailAgent, { policy: POLICY, journal: jl.journal.memory() });
    expect(result.error).toBeInstanceOf(jl.ApprovalRequired);
    expect(String(result.error)).not.toContain("M4");
    expect(String(result.error)).toContain("approver");

    const ungranted = await jl.start(
      async (run) => {
        await run.call(charge, { invoice: 1, amount: 1.0 });
      },
      { grants: ["list_*"], journal: jl.journal.memory() },
    );
    expect(ungranted.error).toBeInstanceOf(jl.CapabilityError);
    expect(String(ungranted.error)).not.toContain("M4");

    const journal = jl.journal.memory();
    await jl.start(emailAgent, { runId: "r", journal, approver: jl.approvals.always(jl.approve()) });
    const exists = await jl.start(emailAgent, { runId: "r", journal }).catch((e: unknown) => e);
    expect(exists).toBeInstanceOf(jl.RunExists);
    expect(String(exists)).not.toContain("later version");

    const other = async (run: jl.Run) => {
      await emailAgent(run);
      return "something else";
    };
    await expect(jl.replay(other, "r", { journal })).rejects.toThrow(/^replay diverged: every call/);
  });
});
