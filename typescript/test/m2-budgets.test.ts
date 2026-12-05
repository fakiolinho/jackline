/**
 * M2: hard budgets. Worst-case reservation, refusals that replay identically,
 * sub-runs carved from their parent, deadlines, oversized tool results.
 */

import { describe, expect, test } from "vitest";

import * as jl from "../src/index.js";
import { sleep, tmpJournal } from "./helpers.js";

/** A mock that costs money like Claude Opus 5.5 and reports real-looking usage. */
function opusMock(n = 100, maxTokens = 4_000) {
  // Realistic usage: input well within the prompt's bound, output at maxTokens.
  const reply = {
    text: "still working…",
    stop_reason: "end_turn",
    usage: { input_tokens: 40, output_tokens: maxTokens },
  };
  return jl.mock.model(
    Array.from({ length: n }, () => reply),
    { name: "opus", priceAs: "claude-opus-5-5", maxTokens },
  );
}

/** Keeps calling the model until something stops it. */
async function runawayAgent(run: jl.Run, model?: jl.Model): Promise<number> {
  const m = model ?? opusMock();
  let calls = 0;
  try {
    for (;;) {
      await run.llm(m, [jl.user("Keep going.")]);
      calls += 1;
    }
  } catch (err) {
    if (err instanceof jl.BudgetExceeded) return calls;
    throw err;
  }
}

class NoCalls extends jl.Model {
  override target = "mock:opus";
  execute(): Promise<jl.ModelResult> {
    throw new Error("replay called the model");
  }
}

const ping = jl.tool({ name: "ping", effect: "read_only" }, () => "pong");

describe("budgets", () => {
  test("a runaway loop stops before it overspends", async () => {
    const result = await jl.start(runawayAgent, { budget: { usd: 1.0 }, journal: jl.journal.memory() });
    expect(result.status, String(result.error)).toBe("completed");
    expect(result.spent.usd!).toBeLessThanOrEqual(1.0);
    // Actual per call: 40 × $4 + 4,000 × $20 per MTok = $0.08016. The loop
    // stops when the next worst case no longer fits, without going over.
    expect(result.value).toBe(12);
    expect(1.0 - result.spent.usd!).toBeLessThan(0.0816);
  });

  test("the refusal replays at the same point", async () => {
    const db = tmpJournal();
    const live = await jl.start(runawayAgent, { budget: { usd: 1.0 }, journal: db, runId: "r" });
    const replayed = await jl.replay((run) => runawayAgent(run, new NoCalls()), "r", { journal: db });
    expect(replayed.value).toBe(live.value);
    const refused = jl.journal.entries("r", { journal: db }).filter((e) => e.kind === "refused");
    expect(refused.length).toBe(1);
    expect((refused[0]!.refusal as { code: string }).code).toBe("budget");
  });

  test("a refusal explains itself", async () => {
    const result = await jl.start(
      async (run) => {
        const err = await run.llm(opusMock(), [jl.user("hi")]).catch((e: unknown) => e);
        expect(err).toBeInstanceOf(jl.BudgetExceeded);
        const e = err as jl.BudgetExceeded;
        expect(e.code).toBe("budget");
        expect(e.dimension).toBe("usd_micros");
        expect(e.needed!).toBeGreaterThan(e.available!);
        expect(e.message).toContain("worst case");
        expect(e.message).toContain("$");
        return "ok";
      },
      { budget: { usd: 0.01 }, journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("ok");
  });

  test("what's left is visible and replays identically", async () => {
    const db = tmpJournal();
    const agent = async (run: jl.Run) => {
      const before = run.remaining;
      await run.llm(opusMock(), [jl.user("hi")]);
      const after = run.remaining;
      return [before.usd, after.usd, run.spent.usd, after.steps];
    };
    const live = await jl.start(agent, { budget: { usd: 2.0, steps: 10 }, journal: db, runId: "r" });
    const [before, after, spent, steps] = live.value as number[];
    expect(before).toBe(2.0);
    expect(spent).toBeCloseTo(0.08016, 10);
    expect(after).toBeCloseTo(2.0 - 0.08016, 10);
    expect(steps).toBe(9);
    const replayed = await jl.replay(agent, "r", { journal: db });
    expect(replayed.value).toEqual(live.value);
  });

  test("a steps limit", async () => {
    const result = await jl.start(
      async (run) => {
        let n = 0;
        try {
          for (;;) {
            await run.call(ping);
            n += 1;
          }
        } catch (err) {
          expect((err as jl.BudgetExceeded).dimension).toBe("steps");
          return n;
        }
      },
      { budget: { steps: 3 }, journal: jl.journal.memory() },
    );
    expect(result.value).toBe(3);
  });

  test("tool costs count against money", async () => {
    const paidSearch = jl.tool({ name: "paid_search", effect: "read_only", cost: 0.4 }, (_: { q: string }) => "result");
    const result = await jl.start(
      async (run) => {
        await run.call(paidSearch, { q: "a" });
        await run.call(paidSearch, { q: "b" });
        await expect(run.call(paidSearch, { q: "c" })).rejects.toThrow(jl.BudgetExceeded);
        return run.spent.usd;
      },
      { budget: { usd: 1.0 }, journal: jl.journal.memory() },
    );
    expect(result.value).toBeCloseTo(0.8, 10);
  });
});

describe("sub-runs", () => {
  test("sub-runs get a slice and return the rest", async () => {
    const result = await jl.start(
      async (run) => {
        const [n, childSpent] = await run.spawn({ usd: 0.3 }, async (research) => {
          expect(run.remaining.usd).toBeCloseTo(0.7, 10);
          const n = await runawayAgent(research, opusMock()); // stopped by the child's slice
          return [n, research.spent.usd!] as const;
        });
        return [n, childSpent, run.remaining.usd!];
      },
      { budget: { usd: 1.0 }, journal: jl.journal.memory() },
    );
    const [n, childSpent, parentLeft] = result.value as number[];
    expect(childSpent).toBeLessThanOrEqual(0.3);
    expect(n).toBe(3);
    expect(parentLeft).toBeCloseTo(1.0 - childSpent!, 10);
  });

  test("a sub-run bigger than what is left is refused", async () => {
    const result = await jl.start(
      async (run) => {
        await expect(run.spawn({ usd: 5.0 }, async () => "never")).rejects.toThrow(jl.BudgetExceeded);
        return "ok";
      },
      { budget: { usd: 1.0 }, journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("ok");
  });

  test("sub-runs replay", async () => {
    const db = tmpJournal();
    const agent = async (run: jl.Run) => {
      const results: number[] = [];
      for (let i = 0; i < 2; i++)
        results.push(await run.spawn({ usd: 0.2 }, (child) => runawayAgent(child, opusMock())));
      return results;
    };
    const live = await jl.start(agent, { budget: { usd: 1.0 }, journal: db, runId: "r" });
    const replayed = await jl.replay(agent, "r", { journal: db });
    expect(live.value).toEqual([2, 2]);
    expect(replayed.value).toEqual(live.value);
  });

  test("sub-runs in parallel branches", async () => {
    const db = tmpJournal();
    const worker = (run: jl.Run, name: string) =>
      run.spawn({ usd: 0.25 }, async (child) => {
        await sleep(Math.random() * 10);
        await child.llm(opusMock(), [jl.user(name)]);
        return name;
      });
    const agent = (run: jl.Run) => run.gather([worker(run, "a"), worker(run, "b"), worker(run, "c")]);
    const live = await jl.start(agent, { budget: { usd: 1.0 }, journal: db, runId: "r" });
    expect(live.value, String(live.error)).toEqual(["a", "b", "c"]);
    const replayed = await jl.replay(agent, "r", { journal: db });
    expect(replayed.value).toEqual(live.value);
  });
});

describe("deadlines, sizes and prices", () => {
  test("a call still running at the deadline is cut off", async () => {
    const db = tmpJournal();
    let toolStarted = false;
    let aborted = false;
    const slowReport = jl.tool({ name: "slow_report", effect: "read_only" }, async (_, ctx) => {
      toolStarted = true;
      ctx.signal.addEventListener("abort", () => (aborted = true));
      await sleep(10_000);
      return "done";
    });
    const agent = async (run: jl.Run) => {
      try {
        await run.call(slowReport);
      } catch (err) {
        if (err instanceof jl.DeadlineExceeded) return "stopped";
        throw err;
      }
    };
    // A budget long enough that a slow CI runner still reaches the call before
    // the deadline (otherwise the kernel refuses it up front: the next test).
    const started = Date.now();
    const live = await jl.start(agent, { budget: { seconds: 1 }, journal: db, runId: "r" });
    expect(live.value).toBe("stopped");
    expect(toolStarted).toBe(true);
    expect(Date.now() - started).toBeLessThan(5_000);
    expect(aborted).toBe(true);
    const replayed = await jl.replay(agent, "r", { journal: db });
    expect(replayed.value).toBe("stopped");
  });

  test("a call proposed after the deadline is refused without running", async () => {
    const db = tmpJournal();
    let toolStarted = false;
    const report = jl.tool({ name: "report", effect: "read_only" }, () => {
      toolStarted = true;
      return "done";
    });
    const agent = async (run: jl.Run) => {
      await sleep(50);
      try {
        await run.call(report);
      } catch (err) {
        if (err instanceof jl.DeadlineExceeded) return "stopped";
        throw err;
      }
    };
    const live = await jl.start(agent, { budget: { seconds: 0.01 }, journal: db, runId: "r" });
    expect(live.value).toBe("stopped");
    expect(toolStarted).toBe(false);
  });

  test("a tool's own TimeoutError is not mistaken for the deadline", async () => {
    // Python's `except TimeoutError` treats a tool's TimeoutError as the run's
    // deadline. Here the two stay apart.
    const flaky = jl.tool({ name: "flaky", effect: "read_only" }, () => {
      throw new DOMException("upstream timed out", "TimeoutError");
    });
    const result = await jl.start(
      async (run) => {
        const err = await run.call(flaky).catch((e: unknown) => e);
        expect(err).not.toBeInstanceOf(jl.DeadlineExceeded);
        expect(err).toBeInstanceOf(jl.EffectFailed);
        return (err as jl.EffectFailed).errorType;
      },
      { budget: { seconds: 30 }, journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("TimeoutError");
  });

  test("no new calls after the deadline", async () => {
    const result = await jl.start(
      async (run) => {
        await sleep(250);
        await expect(run.call(ping)).rejects.toThrow(jl.DeadlineExceeded);
        return "ok";
      },
      { budget: { seconds: 0.2 }, journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("ok");
  });

  test("oversized tool results stay out of the prompt", async () => {
    const fetchPage = jl.tool({ name: "fetch_page", effect: "read_only" }, (_: { url: string }) =>
      "lorem ipsum ".repeat(5_000),
    );
    const result = await jl.start(
      async (run) => {
        const page = await run.call(fetchPage, { url: "https://example.com" });
        await expect(run.llm(opusMock(), [jl.user(page)])).rejects.toThrow(jl.OversizedInput);
        // Trimming it explicitly is fine.
        await run.llm(opusMock(), [jl.user(run.reveal(page).slice(0, 2_000))]);
        return "ok";
      },
      { budget: { maxToolResultTokens: 2_000 }, journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("ok");
  });

  test("a per-call context limit", async () => {
    const result = await jl.start(
      async (run) => {
        await expect(run.llm(opusMock(), [jl.user("x".repeat(50_000))])).rejects.toThrow(jl.ContextTooLarge);
        return "ok";
      },
      { budget: { contextTokens: 20_000 }, journal: jl.journal.memory() },
    );
    expect(result.value, String(result.error)).toBe("ok");
  });

  test("an unknown model with a money budget", async () => {
    const agent = (model: jl.Model) => async (run: jl.Run) => {
      await run.llm(model, [jl.user("hi")]);
    };
    const first = await jl.start(agent(jl.mock.model(["hi"], { priceAs: "acme-large" })), {
      budget: { usd: 1.0 },
      journal: jl.journal.memory(),
    });
    expect(first.error).toBeInstanceOf(jl.NoPrice);

    const second = await jl.start(agent(jl.mock.model(["hi"], { priceAs: "acme-large" })), {
      budget: { usd: 1.0 },
      journal: jl.journal.memory(),
      prices: { "acme-large": { input: 1.0, output: 2.0 } },
    });
    expect(second.status, String(second.error)).toBe("completed");
    expect(second.spent.usd!).toBeGreaterThan(0);
  });

  test("the journal records bounds and actual costs", async () => {
    const db = tmpJournal();
    await jl.start(
      async (run) => {
        await run.llm(opusMock(), [jl.user("hi")]);
      },
      { budget: { usd: 1.0 }, journal: db, runId: "r" },
    );
    const entries = jl.journal.entries("r", { journal: db });
    const intent = entries.find((e) => e.kind === "intent" && e.effect_kind === "llm")!;
    const result = entries.find((e) => e.kind === "result" && e.effect_id === intent.effect_id)!;
    const bound = intent.cost_bound as { usd_micros: number };
    const cost = result.cost as { usd_micros: number };
    expect(cost.usd_micros).toBe(80_160);
    expect(bound.usd_micros).toBeGreaterThanOrEqual(cost.usd_micros);
    expect(result.overshoot).toBe(false);
    expect((entries[0]!.budget as { limits: { usd_micros: number } }).limits.usd_micros).toBe(1_000_000);
    expect(entries[0]!.price_table as string).toMatch(/^anthropic-/);
    expect((entries.at(-1)!.spent as { usd_micros: number }).usd_micros).toBe(80_160);
  });

  test("no reservation in a realistic run overshoots", async () => {
    const db = tmpJournal();
    await jl.start(runawayAgent, { budget: { usd: 1.0 }, journal: db, runId: "r" });
    const results = jl.journal.entries("r", { journal: db }).filter((e) => e.kind === "result");
    expect(results.length).toBeGreaterThan(0);
    expect(results.some((e) => e.overshoot)).toBe(false);
  });
});
