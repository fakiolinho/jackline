/** M1: record runs, replay them offline with zero external calls, and detect divergence. */

import { describe, expect, test } from "vitest";

import * as jl from "../src/index.js";
import { sleep, sqlExec, tmpJournal } from "./helpers.js";

// ---------------------------------------------------------------- a small agent

let searchCalls = 0;

const searchDocs = jl.tool({ name: "search_docs", effect: "read_only" }, async ({ query }: { query: string }) => {
  searchCalls += 1;
  await sleep(Math.random() * 10); // finish in a random order under gather
  return [`doc about ${query}`];
});

const createTicket = jl.tool({ name: "create_ticket", effect: "idempotent" }, ({ title }: { title: string }, ctx) => ({
  id: "T-1",
  title,
  key: ctx.idempotencyKey,
}));

const brokenLookup = jl.tool({ name: "broken_lookup", effect: "read_only" }, (_: { x: number }): number => {
  throw new Error("upstream is down");
});

function makeModel() {
  return jl.mock.model(["Rotate it under Settings → Keys.", "Filed."], { name: "support" });
}

async function supportAgent(run: jl.Run, question: string, model?: jl.Model) {
  const m = model ?? makeModel();
  const started = await run.now();
  const [a] = await run.gather([
    run.call(searchDocs, { query: question }),
    run.call(searchDocs, { query: "security policy" }),
  ]);
  const reply = await run.llm(m, [jl.system("Answer briefly."), jl.user(question), jl.user(a)]);
  const ticket = await run.call(createTicket, { title: reply.text });
  await run.llm(m, [jl.user("Confirm"), jl.user(ticket.id)]);
  return { answer: run.reveal(reply.text), ticket: run.reveal(ticket.id), t: started, n: await run.random() };
}

/** A model that fails the test if it is ever called. */
class ForbiddenModel extends jl.Model {
  override target = "mock:support";
  execute(): Promise<jl.ModelResult> {
    throw new Error("replay must not call the model");
  }
}

// ---------------------------------------------------------------- recording and replay

describe("recording and replay", () => {
  test("record then replay with zero external calls", async () => {
    const db = tmpJournal();
    const live = await jl.start(supportAgent, ["How do I rotate a key?"], { runId: "r1", journal: db });
    expect(live.status, String(live.error)).toBe("completed");
    expect(live.value!.ticket).toBe("T-1");

    searchCalls = 0;
    const replayed = await jl.replay(
      (run, question: string) => supportAgent(run, question, new ForbiddenModel()),
      "r1",
      { journal: db },
    );
    expect(replayed.status, String(replayed.error)).toBe("completed");
    expect(replayed.value).toEqual(live.value); // same answer, same clock, same random number
    expect(searchCalls).toBe(0); // no tool ran
  });

  test("the journal is hash-chained and written ahead", async () => {
    const db = tmpJournal();
    await jl.start(supportAgent, ["q"], { runId: "r1", journal: db });
    const entries = jl.journal.entries("r1", { journal: db });
    const kinds = entries.map((e) => e.kind);
    expect(kinds[0]).toBe("run_started");
    expect(kinds.at(-1)).toBe("run_ended");
    // Every result is preceded by its intent.
    const seen = new Set<unknown>();
    for (const e of entries) {
      if (e.kind === "intent") seen.add(e.effect_id);
      if (e.kind === "result") expect(seen.has(e.effect_id)).toBe(true);
    }
    const ticketIntent = entries.find((e) => e.kind === "intent" && e.target === "create_ticket")!;
    expect(ticketIntent.effect_class).toBe("idempotent");
    expect((ticketIntent.idempotency_key as string).length).toBe(32);
  });

  test("an edited journal is detected", async () => {
    const db = tmpJournal();
    await jl.start(supportAgent, ["q"], { runId: "r1", journal: db });
    await sqlExec(db, "UPDATE entries SET body = replace(body, 'T-1', 'T-9') WHERE kind = 'result'");
    expect(() => jl.journal.entries("r1", { journal: db })).toThrow(jl.JournalTampered);
    await expect(jl.replay(supportAgent, "r1", { journal: db })).rejects.toThrow(jl.JournalTampered);
  });

  test("an added field is detected", async () => {
    const db = tmpJournal();
    await jl.start(supportAgent, ["q"], { runId: "r1", journal: db });
    await sqlExec(db, "UPDATE entries SET body = json_set(body, '$.approved_by', 'mallory') WHERE kind = 'intent'");
    expect(() => jl.journal.entries("r1", { journal: db })).toThrow(/approved_by/);
    expect(() => jl.journal.entries("r1", { journal: db })).toThrow(jl.JournalTampered);
  });

  test("removed last entries are detected", async () => {
    const db = tmpJournal();
    await jl.start(supportAgent, ["q"], { runId: "r1", journal: db });
    await sqlExec(db, "DELETE FROM entries WHERE kind = 'run_ended'");
    expect(() => jl.journal.entries("r1", { journal: db })).toThrow(/entries were removed/);
    await expect(jl.replay(supportAgent, "r1", { journal: db })).rejects.toThrow(jl.JournalTampered);
  });
});

// ---------------------------------------------------------------- divergence

describe("divergence", () => {
  test("a changed tool argument diverges and names the call", async () => {
    const db = tmpJournal();
    await jl.start(supportAgent, ["q"], { runId: "r1", journal: db });

    const changed = async (run: jl.Run, question: string) => {
      await run.now();
      await run.gather([run.call(searchDocs, { query: question }), run.call(searchDocs, { query: "PRIVACY policy" })]);
    };
    const err = await jl.replay(changed, "r1", { journal: db }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(jl.Divergence);
    const msg = (err as Error).message;
    expect(msg).toContain("root#2");
    expect(msg).toContain("security policy");
    expect(msg).toContain("PRIVACY policy");
  });

  test("skipping recorded calls diverges", async () => {
    const db = tmpJournal();
    await jl.start(supportAgent, ["q"], { runId: "r1", journal: db });
    const lazy = async (run: jl.Run) => {
      await run.now();
      return {};
    };
    await expect(jl.replay(lazy, "r1", { journal: db })).rejects.toThrow(/without making recorded calls/);
  });

  test("an extra call diverges", async () => {
    const db = tmpJournal();
    await jl.start(
      async (run) => {
        await run.call(searchDocs, { query: "x" });
      },
      { runId: "r1", journal: db },
    );
    const twoCalls = async (run: jl.Run) => {
      await run.call(searchDocs, { query: "x" });
      await run.call(searchDocs, { query: "y" });
    };
    await expect(jl.replay(twoCalls, "r1", { journal: db })).rejects.toThrow(/no call at that position/);
  });

  test("a different result from the same calls diverges", async () => {
    const db = tmpJournal();
    await jl.start(async (run) => run.reveal(await run.call(searchDocs, { query: "x" })), {
      runId: "r1",
      journal: db,
    });
    const hostNondeterminism = async (run: jl.Run) => {
      await run.call(searchDocs, { query: "x" });
      return Math.random(); // not recorded: breaks replay
    };
    await expect(jl.replay(hostNondeterminism, "r1", { journal: db })).rejects.toThrow(/different result/);
  });

  test("agent code can't swallow a divergence", async () => {
    const db = tmpJournal();
    await jl.start(
      async (run) => {
        await run.call(searchDocs, { query: "x" });
      },
      { runId: "r1", journal: db },
    );
    const swallowing = async (run: jl.Run) => {
      try {
        await run.call(searchDocs, { query: "changed" });
      } catch {
        return "carried on";
      }
    };
    await expect(jl.replay(swallowing, "r1", { journal: db })).rejects.toThrow(jl.Divergence);
  });
});

// ---------------------------------------------------------------- failures, handles, misc

describe("failures, handles and misc", () => {
  test("a tool failure is recorded and replayed identically", async () => {
    const db = tmpJournal();
    const agent = async (run: jl.Run) => {
      try {
        await run.call(brokenLookup, { x: 1 });
      } catch (err) {
        if (err instanceof jl.EffectFailed) return `handled ${err.errorType}: ${err.detail}`;
        throw err;
      }
    };
    const live = await jl.start(agent, { runId: "r1", journal: db });
    const replayed = await jl.replay(agent, "r1", { journal: db });
    expect(live.value).toBe("handled Error: upstream is down");
    expect(replayed.value).toBe(live.value);
  });

  test("a failed agent is recorded as failed", async () => {
    const db = tmpJournal();
    const result = await jl.start(
      async () => {
        throw new RangeError("bad input");
      },
      { runId: "r1", journal: db },
    );
    expect(result.status).toBe("failed");
    expect(result.error).toBeInstanceOf(RangeError);
    const last = jl.journal.entries("r1", { journal: db }).at(-1)!;
    expect(last.status).toBe("failed");
    expect(last.error).toBe("RangeError: bad input");
  });

  test("handles refuse to act like plain values", async () => {
    const result = await jl.start(
      async (run) => {
        const hits = await run.call(searchDocs, { query: "x" });
        // These are exactly the mistakes HandleMisuse exists to catch.
        /* eslint-disable @typescript-eslint/no-base-to-string, @typescript-eslint/restrict-template-expressions */
        expect(() => `${hits}`).toThrow(jl.HandleMisuse);
        expect(() => String(hits)).toThrow(jl.HandleMisuse);
        /* eslint-enable @typescript-eslint/no-base-to-string, @typescript-eslint/restrict-template-expressions */
        expect(() => JSON.stringify(hits)).toThrow(jl.HandleMisuse);
        expect(() => [...(hits as unknown as string[])]).toThrow(jl.HandleMisuse);
        expect(() => (hits as unknown as number) + 1).toThrow(jl.HandleMisuse);
        expect(jl.isHandle(hits)).toBe(true);
        expect(run.reveal(hits.field(0))).toBe("doc about x");
        // A handle can be awaited and returned without being unwrapped.
        expect(jl.isHandle(await hits)).toBe(true);
        return "ok";
      },
      { journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("ok");
  });

  test("run IDs can't be reused", async () => {
    const db = tmpJournal();
    const agent = async () => 1;
    await jl.start(agent, { runId: "r1", journal: db });
    await expect(jl.start(agent, { runId: "r1", journal: db })).rejects.toThrow(jl.RunExists);
  });

  test("replaying an unknown run", async () => {
    await expect(jl.replay(supportAgent, "nope", { journal: tmpJournal() })).rejects.toThrow(jl.RunNotFound);
  });

  test("mocked effects are journaled as mocked", async () => {
    const db = tmpJournal();
    await jl.start(supportAgent, ["q"], { runId: "r1", journal: db });
    const llmIntents = jl.journal
      .entries("r1", { journal: db })
      .filter((e) => e.kind === "intent" && e.effect_kind === "llm");
    expect(llmIntents.length).toBeGreaterThan(0);
    expect(llmIntents.every((e) => e.mocked === true)).toBe(true);
  });

  test("an unrecordable return value fails the run", async () => {
    const result = await jl.start(async () => new Map(), { journal: jl.journal.memory() });
    expect(result.status).toBe("failed");
    expect(String(result.error)).toContain("can't record a value of type Map");
  });
});
