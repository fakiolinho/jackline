import { execFileSync } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

/** A fresh temporary directory. */
export function tmpDir(): string {
  return mkdtempSync(join(tmpdir(), "jackline-"));
}

/** A fresh journal path in its own temporary directory. */
export function tmpJournal(): string {
  return join(tmpDir(), "runs.db");
}

export function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/**
 * Run SQL against a SQLite file from outside Jackline, the way someone
 * editing a journal would. Uses `node:sqlite` where Node has it (22.5+), and
 * Python's sqlite3 otherwise.
 */
export async function sqlExec(path: string, sql: string): Promise<void> {
  try {
    const builtin = "node:sqlite"; // not in @types/node 20
    const { DatabaseSync } = (await import(builtin)) as {
      DatabaseSync: new (p: string) => { exec(s: string): void; close(): void };
    };
    const db = new DatabaseSync(path);
    db.exec(sql);
    db.close();
  } catch (err) {
    if ((err as { code?: string }).code !== "ERR_UNKNOWN_BUILTIN_MODULE") throw err;
    const script =
      "import sqlite3, sys\nc = sqlite3.connect(sys.argv[1])\nc.execute(sys.argv[2])\nc.commit()\nc.close()";
    execFileSync(process.platform === "win32" ? "python" : "python3", ["-c", script, path, sql]);
  }
}
