/**
 * Helper for running the Python `jackline gate` eval/policy gate from Node or
 * Vitest tests. The eval engine lives in the Python package/CLI, so this wraps
 * the CLI and parses its `jackline-ci-gate/1` JSON report.
 */

import { spawnSync } from "node:child_process";

export interface GateOptions {
  /** Journal file passed to `--journal`. */
  journal?: string;
  /** Extra CLI arguments appended before the cases path (for example `--judge-model`, `--policy`). */
  args?: string[];
  /** Executable name/path (default `jackline`, or `JACKLINE_CLI` env). */
  cli?: string;
  /** Environment overrides. */
  env?: Record<string, string>;
}

export interface GateResult {
  /** Exit status of the CLI (0 = gate passed). */
  status: number | null;
  /** True when the CLI exited 0. */
  ok: boolean;
  /** Parsed `jackline-ci-gate/1` report, or null if it could not be parsed. */
  report: Record<string, unknown> | null;
  stdout: string;
  stderr: string;
}

export function buildGateArgs(cases: string, options: GateOptions = {}): string[] {
  const args: string[] = [];
  if (options.journal) args.push("--journal", options.journal);
  args.push("--json", "gate", cases);
  if (options.args) args.push(...options.args);
  return args;
}

export function parseGateReport(stdout: string): Record<string, unknown> | null {
  const text = stdout.trim();
  if (!text) return null;
  try {
    const value = JSON.parse(text) as unknown;
    if (value !== null && typeof value === "object" && !Array.isArray(value)) {
      return value as Record<string, unknown>;
    }
  } catch {
    // Fall through: the CLI may have printed text before JSON or failed early.
  }
  const start = text.lastIndexOf("{");
  const lineStart = text.lastIndexOf("\n", start);
  if (lineStart >= 0) {
    try {
      const value = JSON.parse(text.slice(lineStart + 1)) as unknown;
      if (value !== null && typeof value === "object" && !Array.isArray(value)) {
        return value as Record<string, unknown>;
      }
    } catch {
      // ignore
    }
  }
  return null;
}

/** Run `jackline [--journal JOURNAL] --json gate CASES [args...]` and parse its report. */
export function runGate(cases: string, options: GateOptions = {}): GateResult {
  const cli = options.cli ?? process.env.JACKLINE_CLI ?? "jackline";
  const result = spawnSync(cli, buildGateArgs(cases, options), {
    encoding: "utf8",
    env: { ...process.env, ...(options.env ?? {}) },
  });
  const stdout = result.stdout ?? "";
  const stderr = result.stderr ?? result.error?.message ?? "";
  const report = parseGateReport(stdout);
  const status = result.status;
  const ok = status === 0 && report?.ok !== false;
  return { status, ok, report, stdout, stderr };
}
