/**
 * Labels, policies and capability constraints (spec G3, G4).
 *
 * Everything here builds plain data that the Rust kernel enforces. Policies
 * are declarative, so they can be exported for review and loaded back
 * identically.
 */

import { readFileSync, writeFileSync } from "node:fs";

// ---------------------------------------------------------------- readers and labels

/** Who may receive a value. */
export type Readers = { kind: "public" } | { kind: "only"; principals: string[] };

/** A value's label, as the kernel reports it. */
export interface Label {
  integrity: "trusted" | "untrusted" | "untrusted_typed";
  readers: Readers;
  tags: string[];
  sources: string[];
}

export const readers = {
  /** Anyone may read it. */
  public: { kind: "public" } as Readers,
  /** Nobody outside this run may read it. */
  private: { kind: "only", principals: [] } as Readers,
  /** Only these principals may read it. */
  only(...principals: string[]): Readers {
    return { kind: "only", principals: [...new Set(principals)].sort() };
  },
};

interface KernelLabel {
  integrity: "trusted" | "untrusted" | "untrusted_typed";
  readers: Readers;
  tags: string[];
  sources: string[];
}

function label(
  integrity: "trusted" | "untrusted" | "untrusted_typed",
  readers_: Readers,
  tags: Iterable<string>,
): KernelLabel {
  return { integrity, readers: readers_, tags: [...new Set(tags)].sort(), sources: [] };
}

/** What a tool declares about its output. Trusted configuration (spec N10). */
export class LabelSpec {
  constructor(
    readonly base: KernelLabel,
    readonly fields: Record<string, KernelLabel> = {},
    readonly independentOfArgs = false,
  ) {}

  /** The kernel's form. */
  toKernel(): { base: KernelLabel; fields: Record<string, KernelLabel>; independent_of_args: boolean } {
    return { base: this.base, fields: this.fields, independent_of_args: this.independentOfArgs };
  }
}

export interface TrustedOptions {
  readers?: Readers;
  tags?: Iterable<string>;
  /**
   * Only for tools whose answer is reliable whatever input they get, such as
   * a check that an order belongs to a customer.
   */
  independentOfArgs?: boolean;
}

/**
 * Output the agent may act on: from your own systems, or a verifier.
 *
 * A result is never more trusted than the call that produced it: if the tool
 * is called with untrusted arguments, its result is untrusted too, unless
 * `independentOfArgs` is set.
 */
export function trusted(options: TrustedOptions = {}): LabelSpec {
  return new LabelSpec(
    label("trusted", options.readers ?? readers.public, options.tags ?? []),
    {},
    options.independentOfArgs ?? false,
  );
}

/** Output from the outside world. The default for every tool. */
export function untrusted(options: { readers?: Readers; tags?: Iterable<string> } = {}): LabelSpec {
  return new LabelSpec(label("untrusted", options.readers ?? readers.private, options.tags ?? []));
}

/**
 * Different labels for different top-level fields of a structured result,
 * e.g. `fields({ customer_id: trusted(), body: untrusted() })`.
 */
export function fields(perField: Record<string, LabelSpec>, options: { default?: LabelSpec } = {}): LabelSpec {
  const base = options.default ?? untrusted();
  const out: Record<string, KernelLabel> = {};
  for (const [k, v] of Object.entries(perField)) out[k] = v.base;
  return new LabelSpec(base.base, out, base.independentOfArgs);
}

/** Normalize a document provenance source name to the tag `source:<name>`. */
export function sourceTag(source: string): string {
  if (typeof source !== "string") throw new Error("document source must be a string");
  let name = source.trim();
  if (name.startsWith("source:")) name = name.slice("source:".length);
  name = name.trim();
  if (!name || name.length > 128 || [...name].some((c) => c.charCodeAt(0) < 33 || c === '"' || c === ",")) {
    throw new Error("document source must be 1..128 printable characters without spaces, quotes or commas");
  }
  return `source:${name}`;
}

export interface DocumentOptions extends TrustedOptions {
  /** Trust level for this source; default "untrusted". */
  trust?: "trusted" | "untrusted";
}

/**
 * Label a retrieved document with its provenance and trust level.
 * Adds the normalized `source:<source>` tag so `noFlow`/`blockSource` can
 * constrain where documents from that source may go.
 */
export function document(source: string, options: DocumentOptions = {}): LabelSpec {
  const tag = sourceTag(source);
  const tags = [tag, ...(options.tags ?? [])];
  if ((options.trust ?? "untrusted") === "trusted") {
    return trusted({ readers: options.readers, tags, independentOfArgs: options.independentOfArgs });
  }
  return untrusted({ readers: options.readers, tags });
}

/** Build a `no_flow` rule blocking a source's tagged data from selectors. */
export function blockSource(source: string, options: { into: string[]; destination?: string }): Rule {
  if (!Array.isArray(options.into) || options.into.length === 0 || options.into.some((x) => !x)) {
    throw new Error("blockSource needs a non-empty list of tool.arg selectors");
  }
  return noFlow(sourceTag(source), options);
}

// ---------------------------------------------------------------- policies

/** One policy rule, in the kernel's form. */
export type Rule = Record<string, unknown> & { rule: string };

/**
 * These tools may only be called from a trusted context. With `args`, those
 * arguments must come from trusted data instead.
 *
 * `otherwise: "approve"` asks a human instead of refusing. Tool names may use
 * `*` wildcards. `allowUntrustedTyped: true` also accepts fields from
 * quarantined extraction (`run.extract`) labelled `untrusted_typed`; raw
 * `untrusted` data is still refused.
 */
export function requiresTrusted(
  tools: string | string[],
  options: { args?: string[]; otherwise?: "refuse" | "approve"; allowUntrustedTyped?: boolean } = {},
): Rule {
  return {
    rule: "requires_trusted",
    tools: typeof tools === "string" ? [tools] : [...tools],
    args: options.args ?? null,
    otherwise: options.otherwise ?? "refuse",
    ...(options.allowUntrustedTyped ? { allow_untrusted_typed: true } : {}),
  };
}

/**
 * Values tagged `tags` (wildcards allowed, e.g. `secret:*`) may not flow into
 * these `tool.arg` selectors, unless the value of the `destination` argument
 * is one of the value's permitted readers.
 */
export function noFlow(tags: string, options: { into: string[]; destination?: string }): Rule {
  return { rule: "no_flow", tags, into: [...options.into], destination_arg: options.destination ?? null };
}

/** Calls to these tools from an untrusted context need a human's approval. */
export function approveIfUntrusted(...tools: string[]): Rule {
  return { rule: "approve_if_untrusted", tools };
}

/**
 * A list of rules, evaluated by the kernel on every tool call.
 *
 * Every rule is checked and the strictest outcome wins: refuse, then ask for
 * approval, then allow.
 */
export class Policy {
  constructor(readonly rules: Rule[] = []) {}

  /** The kernel's form. */
  toJSON(): { rules: Rule[] } {
    return { rules: this.rules };
  }

  /** Write the policy for review, as JSON (which is also valid YAML). */
  export(path: string): void {
    writeFileSync(path, JSON.stringify(this.toJSON(), null, 2) + "\n");
  }

  /** Load a policy written by `export` (here or in Python, as JSON). */
  static load(path: string): Policy {
    const data = JSON.parse(readFileSync(path, "utf8")) as { rules?: Rule[] };
    return new Policy([...(data.rules ?? [])]);
  }
}

// ---------------------------------------------------------------- capability constraints

/** A constraint on one argument of a capability. */
export type Constraint =
  | { op: "at_most"; value: number }
  | { op: "at_least"; value: number }
  | { op: "one_of"; values: unknown[] }
  | { op: "equals"; value: unknown }
  | { op: "prefix"; value: string };

export function atMost(value: number): Constraint {
  return { op: "at_most", value };
}

export function atLeast(value: number): Constraint {
  return { op: "at_least", value };
}

export function oneOf(values: Iterable<unknown>): Constraint {
  return { op: "one_of", values: [...values] };
}

export function equals(value: unknown): Constraint {
  return { op: "equals", value };
}

export function prefix(value: string): Constraint {
  return { op: "prefix", value };
}
