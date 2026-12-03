/**
 * M4 demo: a real crash mid-payment, a resume, and a budget stop, with zero
 * duplicate payments.
 *
 * The agent pays invoices in a child process, which is killed
 * (`process.exit`) right after the bank charges the second invoice: no
 * cleanup, no error handling, exactly like a power cut. The parent then
 * resumes the run.
 *
 * Runs without an API key.
 *
 *     npx tsx examples/m4-crash-resume-demo.ts
 */

import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import * as jl from "jackline";

const INVOICES = [
  { id: 1, vendor: "Acme Paper", amount: 120.0 },
  { id: 2, vendor: "Globex Cloud", amount: 480.0 },
  { id: 3, vendor: "Initech Repairs", amount: 75.5 },
  { id: 4, vendor: "Umbrella Couriers", amount: 30.0 },
  { id: 5, vendor: "Hooli Ads", amount: 990.0 },
];
const [mode, workdirArg] = process.argv.slice(2);
const WORKDIR = workdirArg ?? mkdtempSync(join(tmpdir(), "jackline-"));

// ---------------------------------------------------------------- a bank that survives crashes

type Payments = Record<string, { invoice: number; amount: number }>;

function bank(): Payments {
  try {
    return JSON.parse(readFileSync(join(WORKDIR, "bank.json"), "utf8")) as Payments;
  } catch {
    return {};
  }
}

function bankCharge(key: string, invoice: number, amount: number): void {
  const payments = bank();
  if (!(key in payments)) {
    // the bank honours idempotency keys
    payments[key] = { invoice, amount };
    writeFileSync(join(WORKDIR, "bank.json"), JSON.stringify(payments), { flush: true });
  }
}

// ---------------------------------------------------------------- the agent

/** After a crash: ask the bank whether this payment went through. */
function reconcile(_args: Record<string, unknown>, idempotencyKey: string): jl.Receipt {
  const p = bank()[idempotencyKey];
  return p ? jl.committed({ paid: p.amount, invoice: p.invoice }) : jl.notCommitted();
}

const listInvoices = jl.tool({ name: "list_invoices", effect: "read_only" }, () => INVOICES);

/** Charges the bank. Each call also costs $0.10 in API fees. */
const payInvoice = jl.tool(
  { name: "pay_invoice", effect: "irreversible", cost: 0.1, reconcile },
  ({ invoice, amount }: { invoice: number; amount: number }, ctx) => {
    bankCharge(ctx.idempotencyKey, invoice, amount);
    if (process.env.CRASH_AFTER_INVOICE === String(invoice)) process.exit(1); // the process dies right here, after the money moved
    return { paid: amount, invoice };
  },
);

async function payInvoices(run: jl.Run) {
  const paid: number[] = [];
  for (const inv of run.reveal(await run.call(listInvoices))) {
    try {
      const receipt = await run.call(payInvoice, { invoice: inv.id, amount: inv.amount });
      paid.push(run.reveal(receipt).invoice);
    } catch (err) {
      if (err instanceof jl.BudgetExceeded) return { paid, stopped: err.message };
      throw err;
    }
  }
  return { paid, stopped: null };
}

// ---------------------------------------------------------------- the two processes

const JOURNAL = join(WORKDIR, "runs.db");
const BUDGET: jl.Budget = { usd: 0.35 }; // room for three payments' fees

if (mode === "child") {
  await jl.start(payInvoices, { runId: "invoices", journal: JOURNAL, budget: BUDGET, codeVersion: "v1" });
} else {
  console.log("1. Paying invoices in a child process that will be killed mid-payment…");
  const proc = spawnSync(process.execPath, [...process.execArgv, fileURLToPath(import.meta.url), "child", WORKDIR], {
    env: { ...process.env, CRASH_AFTER_INVOICE: "2" },
    stdio: "inherit",
  });
  console.log(`   child exited with code ${proc.status} (killed, no cleanup)`);
  const charged = Object.values(bank())
    .map((p) => p.invoice)
    .sort();
  console.log(`   bank now shows: ${JSON.stringify(charged)}  ← invoice 2 was charged before the crash`);
  const tail = jl.journal.entries("invoices", { journal: JOURNAL }).slice(-2);
  console.log(
    `   journal ends with: ${JSON.stringify(tail.map((e) => [e.kind, e.target ?? ""]))}  ← intent, no result\n`,
  );

  console.log("2. Resuming in this process…");
  const result = await jl.resume(payInvoices, "invoices", { journal: JOURNAL, codeVersion: "v1" });
  console.log(`   status: ${result.status}`);
  console.log(`   invoices paid by the run, before and after the crash: ${JSON.stringify(result.value!.paid)}`);
  console.log(`   stopped because: ${result.value!.stopped}`);
  console.log(`   fees spent: $${result.spent.usd!.toFixed(2)} of $${BUDGET.usd!.toFixed(2)}\n`);

  const payments = Object.values(bank())
    .map((p) => p.invoice)
    .sort();
  console.log(`3. The bank: ${payments.length} payments for invoices ${JSON.stringify(payments)}`);
  const duplicates = payments.length - new Set(payments).size;
  console.log(`   duplicate payments: ${duplicates}`);
  if (duplicates !== 0 || JSON.stringify(payments) !== "[1,2,3]") throw new Error("unexpected payments");

  const kinds = jl.journal.entries("invoices", { journal: JOURNAL }).map((e) => e.kind);
  const count = (k: string) => kinds.filter((x) => x === k).length;
  console.log(
    `\n4. Journal: ${kinds.length} entries, including ${count("resumed")} resume and ` +
      `${count("in_doubt_resolved")} in-doubt payment settled by asking the bank`,
  );
  const replayed = await jl.replay(payInvoices, "invoices", { journal: JOURNAL });
  const same = JSON.stringify(replayed.value) === JSON.stringify(result.value);
  console.log(`   offline replay of the whole run, crash included: same result = ${same}`);
}
