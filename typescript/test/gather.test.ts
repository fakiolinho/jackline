/**
 * run.gather: call identities are fixed when calls are made, so replay is
 * deterministic whatever order concurrent work finishes in.
 */

import { describe, expect, test } from "vitest";

import * as jl from "../src/index.js";
import { sleep, tmpJournal } from "./helpers.js";

/** Per-query delays, so a test decides the order calls finish in. */
let delays: Record<string, number> = {};

const fetchDoc = jl.tool({ name: "fetch_doc", effect: "read_only" }, async ({ q }: { q: string }) => {
  await sleep(delays[q] ?? 0);
  return `doc ${q}`;
});

function intents(db: string, runId = "r") {
  return jl.journal
    .entries(runId, { journal: db })
    .filter((e) => e.kind === "intent")
    .map((e) => {
      const id = e.identity as { task_path: string; seq: number };
      return `${id.task_path}#${id.seq} ${JSON.stringify((e.args as { q?: string }).q ?? e.target)}`;
    });
}

describe("gather", () => {
  test("promises keep the identity they got when the call was made, whatever finishes first", async () => {
    const db = tmpJournal();
    const agent = async (run: jl.Run) => {
      const docs = await run.gather([
        run.call(fetchDoc, { q: "a" }),
        run.call(fetchDoc, { q: "b" }),
        run.call(fetchDoc, { q: "c" }),
      ]);
      return docs.map((d) => run.reveal(d));
    };
    delays = { a: 60, b: 30, c: 0 }; // finish in reverse order
    const live = await jl.start(agent, { runId: "r", journal: db });
    expect(live.value).toEqual(["doc a", "doc b", "doc c"]);
    expect(intents(db)).toEqual(['root#0 "a"', 'root#1 "b"', 'root#2 "c"']);

    delays = { a: 0, b: 30, c: 60 };
    for (let i = 0; i < 3; i++) {
      const replayed = await jl.replay(agent, "r", { journal: db });
      expect(replayed.value).toEqual(live.value);
    }
  });

  test("functions run as branches with their own task paths", async () => {
    const db = tmpJournal();
    const branch = (run: jl.Run, name: string) => async () => {
      const first = await run.call(fetchDoc, { q: `${name}1` });
      const second = await run.call(fetchDoc, { q: `${name}2` });
      return [run.reveal(first), run.reveal(second)];
    };
    const agent = (run: jl.Run) => run.gather([branch(run, "x"), branch(run, "y")]);

    delays = { x1: 40, x2: 0, y1: 0, y2: 40 };
    const live = await jl.start(agent, { runId: "r", journal: db });
    expect(live.value).toEqual([
      ["doc x1", "doc x2"],
      ["doc y1", "doc y2"],
    ]);
    expect(intents(db).sort()).toEqual(['root/0/0#0 "x1"', 'root/0/0#1 "x2"', 'root/0/1#0 "y1"', 'root/0/1#1 "y2"']);

    // In the opposite order, a replay matches every call to its recording.
    delays = { x1: 0, x2: 40, y1: 40, y2: 0 };
    const replayed = await jl.replay(agent, "r", { journal: db });
    expect(replayed.value).toEqual(live.value);
  });

  test("a slow cost estimate doesn't reorder identities", async () => {
    // The first call's worst-case cost takes longer to work out (as with
    // token counting over the network) than the second's.
    class SlowCost extends jl.mock.MockModel {
      override async costRequest(request: Record<string, unknown>) {
        const prompt = JSON.stringify(request.messages);
        await sleep(prompt.includes("slow") ? 50 : 0);
        return super.costRequest(request);
      }
    }
    const db = tmpJournal();
    const model = new SlowCost(["one", "two"], { name: "m" });
    const agent = async (run: jl.Run) => {
      const [a, b] = await run.gather([run.llm(model, [jl.user("slow")]), run.llm(model, [jl.user("fast")])]);
      const t = await run.now();
      return [run.reveal(a.text), run.reveal(b.text), typeof t];
    };
    const live = await jl.start(agent, { runId: "r", journal: db });
    expect(live.status, String(live.error)).toBe("completed");
    const order = jl.journal
      .entries("r", { journal: db })
      .filter((e) => e.kind === "intent")
      .map((e) => [(e.identity as { seq: number }).seq, e.effect_kind]);
    expect(order).toEqual([
      [0, "llm"],
      [1, "llm"],
      [2, "host"],
    ]);
    const first = jl.journal.entries("r", { journal: db }).find((e) => e.kind === "intent")!;
    expect(JSON.stringify(first.args)).toContain("slow");

    class NoCalls extends jl.Model {
      override target = "mock:m";
      execute(): Promise<jl.ModelResult> {
        throw new Error("replay called the model");
      }
    }
    const replayAgent = async (run: jl.Run) => {
      const m = new NoCalls();
      const [a, b] = await run.gather([run.llm(m, [jl.user("slow")]), run.llm(m, [jl.user("fast")])]);
      const t = await run.now();
      return [run.reveal(a.text), run.reveal(b.text), typeof t];
    };
    const replayed = await jl.replay(replayAgent, "r", { journal: db });
    expect(replayed.value).toEqual(live.value);
  });

  test("calls made in the same tick are numbered in the order they were made", async () => {
    const db = tmpJournal();
    const agent = async (run: jl.Run) => {
      const pending = ["p", "q", "r", "s"].map((q) => run.call(fetchDoc, { q }));
      const results = await Promise.all(pending);
      return results.map((h) => run.reveal(h));
    };
    delays = { p: 30, q: 0, r: 20, s: 10 };
    await jl.start(agent, { runId: "r", journal: db });
    expect(intents(db)).toEqual(['root#0 "p"', 'root#1 "q"', 'root#2 "r"', 'root#3 "s"']);
    delays = {};
    const replayed = await jl.replay(agent, "r", { journal: db });
    expect(replayed.value).toEqual(["doc p", "doc q", "doc r", "doc s"]);
  });
});
