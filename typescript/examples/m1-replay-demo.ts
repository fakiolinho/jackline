/**
 * M1 demo: record an agent run, replay it offline, catch a changed call.
 *
 * Runs without an API key: the model is a scripted mock, which Jackline
 * checks and journals exactly like a real one.
 *
 *     npx tsx examples/m1-replay-demo.ts
 */

import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import * as jl from "jackline";

let toolCalls = 0;

const lookupOrder = jl.tool({ name: "lookup_order", effect: "read_only" }, async ({ orderId }: { orderId: string }) => {
  toolCalls += 1;
  return { id: orderId, total: 42.5, status: "delivered" };
});

const sendReply = jl.tool(
  { name: "send_reply", effect: "irreversible" },
  async (_: { ticketId: string; body: unknown }, ctx) => {
    toolCalls += 1;
    return `sent (idempotency key ${ctx.idempotencyKey.slice(0, 8)}…)`;
  },
);

function scriptedModel() {
  return jl.mock.model(["Your order 1042 was delivered; total $42.50."], { name: "support" });
}

async function supportAgent(run: jl.Run, ticketId: string, orderId: string, model?: jl.Model): Promise<string> {
  const m = model ?? scriptedModel();
  const order = await run.call(lookupOrder, { orderId });
  const reply = await run.llm(m, [jl.system("Answer the customer in one sentence."), jl.user(order)]);
  const receipt = await run.call(sendReply, { ticketId, body: reply.text });
  return run.reveal(receipt);
}

/** Stands in for the model during replay and fails if it is ever called. */
class NoNetworkModel extends jl.Model {
  override target = "mock:support";
  execute(): Promise<jl.ModelResult> {
    throw new Error("replay called the model");
  }
}

const db = join(mkdtempSync(join(tmpdir(), "jackline-")), "runs.db");

console.log("1. Recording a live run");
const live = await jl.start(supportAgent, ["T-77", "1042"], { runId: "ticket-T-77", journal: db });
console.log(`   result: ${String(live.value)}`);
console.log(`   tool calls made: ${toolCalls}`);
for (const e of jl.journal.entries("ticket-T-77", { journal: db })) {
  const detail = String((e.target as string | undefined) ?? (e.status as string | undefined) ?? e.kind);
  console.log(`   #${String(e.seq).padEnd(2)} ${e.kind.padEnd(12)} ${detail.padEnd(14)} ${e.hash.slice(0, 12)}…`);
}

console.log("\n2. Replaying offline");
toolCalls = 0;
const replayed = await jl.replay(
  (run, ticketId: string, orderId: string) => supportAgent(run, ticketId, orderId, new NoNetworkModel()),
  "ticket-T-77",
  { journal: db },
);
console.log(`   result: ${String(replayed.value)}`);
console.log(`   tool calls made: ${toolCalls}, model calls made: 0`);
if (replayed.value !== live.value || toolCalls !== 0) throw new Error("replay differed");

console.log("\n3. Replaying after someone changed the agent");
const changedAgent = async (run: jl.Run) => {
  await run.call(lookupOrder, { orderId: "9917" }); // a different order than recorded
  return "?";
};
try {
  await jl.replay(changedAgent, "ticket-T-77", { journal: db });
} catch (err) {
  if (!(err instanceof jl.Divergence)) throw err;
  console.log(`   Divergence: ${err.message}`);
}
