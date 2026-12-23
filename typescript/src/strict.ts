/**
 * Best-effort runtime guard against unmediated network calls.
 *
 * `strict(fn)` patches `net.Socket.prototype.connect` while it is active.
 * Connections opened during a Jackline-mediated effect (a tool, model adapter,
 * approver or reconciler) are allowed; TCP connections opened by host code
 * outside one are refused or warned about. Subprocesses, worker threads,
 * native code, Unix domain sockets, UDP and already-open sockets are not
 * intercepted. Use a sandbox for hard isolation.
 */

import { AsyncLocalStorage } from "node:async_hooks";
import * as net from "node:net";

import { UnmediatedCall } from "./errors.js";

export interface StrictOptions {
  /** Refuse with `UnmediatedCall` (the default) or emit a Node warning. */
  mode?: "refuse" | "warn";
}

const mediated = new AsyncLocalStorage<boolean>();

let depth = 0;
let refuse = 0;
let savedConnect: PropertyDescriptor | undefined;

/** Internal: mark the current async context as inside a mediated effect. */
export function withMediatedEffect<T>(fn: () => T): T {
  return mediated.run(true, fn);
}

function check(what: string): void {
  if (mediated.getStore()) return;
  const message = `unmediated ${what} outside a Jackline-mediated effect; call it through a Jackline tool or model adapter`;
  if (refuse > 0) throw new UnmediatedCall(message);
  process.emitWarning(message, { code: "JACKLINE_UNMEDIATED_CALL", type: "JacklineUnmediatedCallWarning" });
}

function isNetworkConnect(args: unknown[]): boolean {
  const first = args[0];
  if (typeof first === "number") return true;
  if (typeof first === "object" && first !== null && "port" in first) return true;
  return false;
}

type ConnectFn = (this: net.Socket, ...args: unknown[]) => net.Socket;

function install(): void {
  if (savedConnect !== undefined) return;
  savedConnect = Object.getOwnPropertyDescriptor(net.Socket.prototype, "connect");
  const original = savedConnect?.value as ConnectFn;
  const guarded = function (this: net.Socket, ...args: unknown[]): net.Socket {
    if (isNetworkConnect(args)) check("network connection");
    return original.apply(this, args);
  };
  Object.defineProperty(net.Socket.prototype, "connect", {
    value: guarded,
    configurable: true,
    writable: true,
  });
}

function uninstall(): void {
  if (savedConnect === undefined) return;
  Object.defineProperty(net.Socket.prototype, "connect", savedConnect);
  savedConnect = undefined;
}

function enter(mode: "refuse" | "warn"): void {
  if (depth === 0) install();
  depth += 1;
  if (mode === "refuse") refuse += 1;
}

function exit(mode: "refuse" | "warn"): void {
  if (mode === "refuse") refuse -= 1;
  depth -= 1;
  if (depth === 0) uninstall();
}

function isPromiseLike(value: unknown): value is PromiseLike<unknown> {
  return (
    (typeof value === "object" || typeof value === "function") &&
    value !== null &&
    typeof (value as { then?: unknown }).then === "function"
  );
}

/**
 * Run `fn` with strict mode active. For an async callback the guard stays
 * active until the returned promise settles. Nested calls share one patch;
 * any active refuse context wins over warn.
 */
export function strict<T>(fn: () => T, options: StrictOptions = {}): T {
  const mode = options.mode ?? "refuse";
  if (mode !== "refuse" && mode !== "warn") {
    throw new TypeError("strict mode must be 'refuse' or 'warn'");
  }
  enter(mode);
  let left = false;
  const leave = () => {
    if (left) return;
    left = true;
    exit(mode);
  };
  let result: T;
  try {
    result = fn();
  } catch (err) {
    leave();
    throw err;
  }
  if (isPromiseLike(result)) {
    return Promise.resolve(result).finally(leave) as T;
  }
  leave();
  return result;
}
