/**
 * Runs one agent from payments.ts in its own process, so tests can kill it
 * mid-run (`CRASH=before|after`) or pause it for a human and resume it in
 * another process.
 *
 *     node --import tsx test/fixtures/child.ts AGENT BANK_DIR JOURNAL [RUN_ID] [OPTIONS_JSON]
 */

import * as jl from "../../src/index.js";
import { AGENTS, POLICY, setBankDir } from "./payments.js";

const [agentName, bankDir, journal, runId = "r", optionsJson = "{}"] = process.argv.slice(2);
setBankDir(bankDir!);
const options = JSON.parse(optionsJson) as { budget?: jl.Budget; codeVersion?: string; pause?: boolean };

const result = await jl.start(AGENTS[agentName!]!, {
  runId,
  journal: journal!,
  budget: options.budget,
  codeVersion: options.codeVersion,
  ...(options.pause ? { policy: POLICY, approver: jl.approvals.pause() } : {}),
});
process.stdout.write(JSON.stringify({ status: result.status, pending: result.pending, value: result.value }));
