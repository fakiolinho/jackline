/**
 * Agents and tools for the crash and approval tests. The bank keeps its state
 * in a JSON file, so it survives a process that dies mid-payment. Imported by
 * the tests and by `child.ts`, which runs an agent in a separate Node process.
 */

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import * as jl from "../../src/index.js";

let bankDir = process.env.BANK_DIR ?? "";

export function setBankDir(dir: string): void {
  bankDir = dir;
}

type Payments = Record<string, number>; // idempotency key -> amount

export function payments(): Payments {
  try {
    return JSON.parse(readFileSync(join(bankDir, "bank.json"), "utf8")) as Payments;
  } catch {
    return {};
  }
}

/** Dies like a power cut: no cleanup, no exception handling. */
function crash(): never {
  process.exit(1);
}

/**
 * An external payment provider. It honours idempotency keys. In a child
 * process, `CRASH=before` or `CRASH=after` kills the process on the first
 * payment, before or after the bank records it.
 */
function bankPay(key: string, amount: number): { paid: number; key: string } {
  if (process.env.CRASH === "before") crash();
  const p = payments();
  if (!(key in p)) {
    p[key] = amount;
    writeFileSync(join(bankDir, "bank.json"), JSON.stringify(p));
  }
  if (process.env.CRASH === "after") crash();
  return { paid: amount, key };
}

/** Asks the bank whether a payment with this idempotency key went through. */
function checkPayment(_args: Record<string, unknown>, key: string): jl.Receipt {
  const p = payments();
  return key in p ? jl.committed({ paid: p[key], key }) : jl.notCommitted();
}

export const pay = jl.tool(
  { name: "pay", effect: "irreversible", cost: 0.1, reconcile: checkPayment },
  ({ amount }: { invoice: number; amount: number }, ctx) => bankPay(ctx.idempotencyKey, amount),
);

export const payUnreconciled = jl.tool(
  { name: "pay_unreconciled", effect: "irreversible", cost: 0.1 },
  ({ amount }: { invoice: number; amount: number }, ctx) => bankPay(ctx.idempotencyKey, amount),
);

export const listInvoices = jl.tool({ name: "list_invoices", effect: "read_only" }, () => [
  { id: 1, amount: 30.0 },
  { id: 2, amount: 45.0 },
  { id: 3, amount: 12.5 },
]);

export async function payAll(run: jl.Run) {
  const receipts: { paid: number; key: string }[] = [];
  for (const inv of run.reveal(await run.call(listInvoices))) {
    receipts.push(run.reveal(await run.call(pay, { invoice: inv.id, amount: inv.amount })));
  }
  return receipts;
}

export async function payOneUnreconciled(run: jl.Run) {
  return run.reveal(await run.call(payUnreconciled, { invoice: 1, amount: 30.5 }));
}

export async function v1(run: jl.Run) {
  await run.call(listInvoices);
  await run.call(pay, { invoice: 1, amount: 30.0 });
}

export async function v2(run: jl.Run) {
  await run.call(listInvoices);
  await run.call(pay, { invoice: 1, amount: 31.0 }); // changed
}

export async function subRunPayer(run: jl.Run) {
  const childSpent = await run.spawn({ usd: 0.5 }, { grants: [run.grant(pay)] }, async (payer) => {
    for (const inv of run.reveal(await run.call(listInvoices))) {
      await payer.call(pay, { invoice: inv.id, amount: inv.amount });
    }
    return payer.spent.usd;
  });
  return { childSpent, left: run.remaining.usd };
}

export async function parallelPayer(run: jl.Run) {
  const receipts = await run.gather([1, 2, 3].map((i) => run.call(pay, { invoice: i, amount: i * 10 + 0.5 })));
  return receipts.map((r) => run.reveal(r).paid).sort((a, b) => a - b);
}

// ---------------------------------------------------------------- approvals

export const readEmail = jl.tool({ name: "read_email", effect: "read_only" }, () => "Please pay invoice 2 now.");

export async function emailAgent(run: jl.Run) {
  const email = await run.call(readEmail);
  if (run.reveal(email).includes("pay")) {
    // an untrusted branch
    return run.reveal(await run.call(pay, { invoice: 2, amount: 45.0 }));
  }
  return {};
}

export const POLICY = new jl.Policy([jl.requiresTrusted("pay", { otherwise: "approve" })]);

export const AGENTS: Record<string, jl.Agent> = {
  payAll,
  payOneUnreconciled,
  v1,
  subRunPayer,
  parallelPayer,
  emailAgent,
};
