/** Journals: where runs are recorded, and reading them back. */

import { memoryKernel, openKernel, type NativeKernel } from "./native.js";

/**
 * An open journal. Pass it as `journal` to `start`, `replay` and `resume`, or
 * pass a file path instead (the default is `jackline.db`).
 */
export class Journal {
  /** @internal */
  constructor(readonly kernel: NativeKernel) {}

  /** A run's journal entries, oldest first. Throws `JournalTampered` if the hash chain is broken. */
  entries(runId: string): JournalEntry[] {
    return this.kernel.entries(runId) as JournalEntry[];
  }

  /** IDs of all runs in this journal. */
  runs(): string[] {
    return this.kernel.listRuns();
  }
}

/** Where a run is recorded: a SQLite file path, or an open journal. */
export type JournalLike = string | Journal;

/**
 * A journal entry, in the shared journal format (the same as Python's, so the
 * `jackline` CLI can inspect it). Keys are the format's own snake_case names.
 */
export interface JournalEntry {
  kind: string;
  seq: number;
  hash: string;
  [key: string]: unknown;
}

/** Open (or create) a SQLite journal file. */
export function open(path: string): Journal {
  return new Journal(openKernel(path));
}

/** An in-memory journal, for tests. */
export function memory(): Journal {
  return new Journal(memoryKernel());
}

/** @internal */
export function openJournal(journal: JournalLike | undefined): Journal {
  if (journal instanceof Journal) return journal;
  return open(journal ?? "jackline.db");
}

/**
 * A run's journal entries, oldest first. Throws `JournalTampered` if the hash
 * chain is broken.
 */
export function entries(runId: string, options: { journal?: JournalLike } = {}): JournalEntry[] {
  return openJournal(options.journal).entries(runId);
}

/** IDs of all runs in a journal. */
export function runs(options: { journal?: JournalLike } = {}): string[] {
  return openJournal(options.journal).runs();
}
