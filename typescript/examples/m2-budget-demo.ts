/**
 * M2 demo: a runaway agent loop stopped by a hard budget.
 *
 * Runs without an API key: the model is a scripted mock that costs money like
 * Claude Opus 5.5 ($4 / $20 per million tokens), using Jackline's price table.
 *
 *     npx tsx examples/m2-budget-demo.ts
 */

import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import * as jl from "jackline";

function opusLike() {
  // Every call uses its full 4,000 output tokens, like a model stuck in a loop.
  const reply = { text: "Let me check that again…", usage: { input_tokens: 1_200, output_tokens: 4_000 } };
  return jl.mock.model(
    Array.from({ length: 1_000 }, () => reply),
    { name: "opus", priceAs: "claude-opus-5-5", maxTokens: 4_000 },
  );
}

/** A search API that costs 2 cents per call. */
const paidSearch = jl.tool(
  { name: "paid_search", effect: "read_only", cost: 0.02 },
  async ({ query }: { query: string }) => [`result for ${query}`],
);

async function stuckAgent(run: jl.Run) {
  const model = opusLike();
  const history: jl.Message[] = [jl.user("Find the cheapest flight to Lisbon. ".repeat(30))];
  let calls = 0;

  // A research sub-agent gets a fixed slice; whatever it doesn't use comes back.
  const researchSpent = await run.spawn(
    { usd: 0.25, steps: 10 },
    { grants: [run.grant(paidSearch)] },
    async (research) => {
      for (const query of ["flights", "airports", "baggage", "visas", "weather", "hotels"]) {
        try {
          await research.call(paidSearch, { query });
        } catch (err) {
          if (err instanceof jl.BudgetExceeded) break;
          throw err;
        }
      }
      return research.spent.usd ?? 0;
    },
  );

  // The main loop never decides it's done.
  try {
    for (;;) {
      const reply = await run.llm(model, history);
      history.push(jl.assistant(reply.text), jl.user("Are you sure? Check again."));
      calls += 1;
    }
  } catch (err) {
    if (!(err instanceof jl.BudgetExceeded)) throw err;
    return { modelCalls: calls, researchSpent, stoppedBecause: err.message };
  }
}

const db = join(mkdtempSync(join(tmpdir(), "jackline-")), "runs.db");
const budget: jl.Budget = { usd: 2.0, minutes: 5 };

console.log(`Budget: $${budget.usd!.toFixed(2)}, ${budget.minutes} minutes\n`);
const result = await jl.start(stuckAgent, { runId: "lisbon", journal: db, budget });
const v = result.value!;
console.log(`Model calls before the budget stopped the loop: ${v.modelCalls}`);
console.log(`Research sub-agent spent: $${v.researchSpent.toFixed(2)} of its $0.25 slice`);
console.log(`Stopped because: ${v.stoppedBecause}`);
console.log(`\nTotal spent: $${result.spent.usd!.toFixed(4)} of $${budget.usd!.toFixed(2)}  (never more)`);
console.log(
  `Tokens: ${result.spent.inputTokens!.toLocaleString("en")} in, ${result.spent.outputTokens!.toLocaleString("en")} out; steps: ${result.spent.steps}`,
);

const entries = jl.journal.entries("lisbon", { journal: db });
const over = entries.filter((e) => e.kind === "result" && e.overshoot);
const refused = entries.filter((e) => e.kind === "refused");
console.log(`\nJournal: ${entries.length} entries, ${refused.length} refusals recorded, ${over.length} overshoots`);

const replayed = await jl.replay(stuckAgent, "lisbon", { journal: db });
const same = JSON.stringify(replayed.value) === JSON.stringify(v);
console.log(`Replay: same result = ${same}, refused at the same call, no model or tool calls`);
