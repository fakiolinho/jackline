/**
 * Best-effort runtime guard against unmediated network and subprocess calls.
 *
 * `strict(fn)` patches `net.Socket.prototype.connect` and `child_process`
 * spawns while it is active. Connections and subprocesses opened during a
 * Jackline-mediated effect (a tool, model adapter, approver or reconciler) are
 * allowed; ones opened by host code outside one are refused or warned about.
 * UDP sends (`dgram.Socket.prototype.send`) and DNS lookups (`dns.lookup` and
 * the `dns.resolve*`/`reverse` functions plus `dns.promises`) are guarded too,
 * and creating a `worker_threads.Worker` from host code is refused. A worker
 * created inside a mediated effect still doesn't inherit the async context, so
 * its own calls aren't guarded unless strict mode is active inside it. Native
 * code, Unix domain sockets and already-open sockets are not intercepted. Use
 * a sandbox for hard isolation.
 */

import { AsyncLocalStorage } from "node:async_hooks";
import { createRequire, syncBuiltinESMExports } from "node:module";
import * as net from "node:net";

import { UnmediatedCall } from "./errors.js";

export interface StrictOptions {
  /** Refuse with `UnmediatedCall` (the default) or emit a Node warning. */
  mode?: "refuse" | "warn";
}

interface EffectState {
  active: boolean;
}

const mediated = new AsyncLocalStorage<EffectState>();

let depth = 0;
let refuse = 0;
let savedConnect: PropertyDescriptor | undefined;
let savedSpawn: PropertyDescriptor | undefined;
let savedDgramSend: PropertyDescriptor | undefined;
let savedFetch: PropertyDescriptor | undefined;
let savedDns: Record<string, unknown> | undefined;
let savedDnsPromises: Record<string, unknown> | undefined;
let savedResolver: Record<string, unknown> | undefined;
let savedResolverPromises: Record<string, unknown> | undefined;
let savedWorker: PropertyDescriptor | undefined;
let savedSync: Record<string, unknown> | undefined;

/** Internal: mark the current async context as inside a mediated effect. */
export function withMediatedEffect<T>(fn: () => T): T {
  const state: EffectState = { active: true };
  const deactivate = () => {
    state.active = false;
  };
  try {
    const result = mediated.run(state, fn);
    if (isPromiseLike(result)) {
      return Promise.resolve(result).finally(deactivate) as T;
    }
    deactivate();
    return result;
  } catch (err) {
    deactivate();
    throw err;
  }
}

export interface MediatedScope {
  /** Run `fn` inside this scope's mediated state. */
  run<T>(fn: () => T): T;
  /** Permanently deactivate the scope (for example when a deadline aborts work). */
  deactivate(): void;
}

/**
 * Create a mediated-effect scope that can be deactivated explicitly, so work
 * that outlives a deadline loses mediation immediately instead of keeping the
 * inherited async context marked as mediated until it settles.
 */
export function mediatedScope(): MediatedScope {
  const state: EffectState = { active: true };
  return {
    run<T>(fn: () => T): T {
      return mediated.run(state, fn);
    },
    deactivate() {
      state.active = false;
    },
  };
}

function check(what: string): void {
  if (mediated.getStore()?.active) return;
  const message = `unmediated ${what} outside a Jackline-mediated effect; call it through a Jackline tool or model adapter`;
  if (refuse > 0) throw new UnmediatedCall(message);
  process.emitWarning(message, { code: "JACKLINE_UNMEDIATED_CALL", type: "JacklineUnmediatedCallWarning" });
}

function isNetworkConnect(args: unknown[]): boolean {
  const first = args[0];
  // Node's internal net.connect/http paths call socket.connect(normalizeArgs(...)),
  // which passes the normalised arguments as an array.
  if (Array.isArray(first)) return isNetworkConnect(first);
  if (typeof first === "number") return true;
  if (typeof first === "object" && first !== null && "port" in first) return true;
  return false;
}

type ConnectFn = (this: net.Socket, ...args: unknown[]) => net.Socket;

type AnyFn = (...args: unknown[]) => unknown;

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

  const fetchDescriptor = Object.getOwnPropertyDescriptor(globalThis, "fetch");
  if (fetchDescriptor !== undefined && typeof fetchDescriptor.value === "function") {
    savedFetch = fetchDescriptor;
    const originalFetch = fetchDescriptor.value as AnyFn;
    const guardedFetch = function (this: unknown, ...args: unknown[]): unknown {
      check("network connection");
      return originalFetch.apply(this, args);
    };
    Object.defineProperty(globalThis, "fetch", {
      value: guardedFetch,
      configurable: true,
      writable: true,
    });
  }

  const require = createRequire(import.meta.url);
  const dns = require("node:dns") as Record<string, AnyFn> & {
    promises?: Record<string, AnyFn>;
  };
  const dnsNames = [
    "lookup",
    "lookupService",
    "resolve",
    "resolve4",
    "resolve6",
    "resolveAny",
    "resolveCname",
    "resolveMx",
    "resolveNs",
    "resolveTxt",
    "resolveSrv",
    "resolvePtr",
    "resolveNaptr",
    "resolveSoa",
    "resolveCaa",
    "reverse",
  ];
  savedDns = {};
  for (const name of dnsNames) {
    const originalFn = dns[name];
    if (typeof originalFn !== "function") continue;
    savedDns[name] = originalFn;
    dns[name] = function (this: unknown, ...args: unknown[]): unknown {
      check("DNS lookup");
      return originalFn.apply(this, args);
    };
  }
  if (dns.promises !== undefined) {
    savedDnsPromises = {};
    for (const name of dnsNames) {
      const originalFn = dns.promises[name];
      if (typeof originalFn !== "function") continue;
      savedDnsPromises[name] = originalFn;
      dns.promises[name] = function (this: unknown, ...args: unknown[]): unknown {
        check("DNS lookup");
        return originalFn.apply(this, args);
      };
    }
  }
  // `new dns.Resolver()` instances use methods on the class prototype rather
  // than the module functions patched above.
  const patchResolver = (target: unknown, saved: Record<string, unknown>): boolean => {
    const proto = (target as { prototype?: Record<string, unknown> } | undefined)?.prototype;
    if (proto === undefined) return false;
    let patched = false;
    for (const name of dnsNames) {
      const originalFn = proto[name];
      if (typeof originalFn !== "function") continue;
      saved[name] = originalFn;
      proto[name] = function (this: unknown, ...args: unknown[]): unknown {
        check("DNS lookup");
        return (originalFn as AnyFn).apply(this, args);
      };
      patched = true;
    }
    return patched;
  };
  savedResolver = {};
  if (!patchResolver(dns.Resolver, savedResolver)) savedResolver = undefined;
  if (dns.promises !== undefined) {
    savedResolverPromises = {};
    if (!patchResolver(dns.promises.Resolver, savedResolverPromises)) savedResolverPromises = undefined;
  }

  const dgram = require("node:dgram") as {
    Socket?: { prototype: Record<string, unknown> };
  };
  const dgramPrototype = dgram.Socket?.prototype;
  if (dgramPrototype !== undefined) {
    savedDgramSend = Object.getOwnPropertyDescriptor(dgramPrototype, "send");
    const originalSend = savedDgramSend?.value as AnyFn | undefined;
    if (originalSend !== undefined) {
      const guardedSend = function (this: unknown, ...args: unknown[]): unknown {
        check("network connection");
        return originalSend.apply(this, args);
      };
      Object.defineProperty(dgramPrototype, "send", {
        value: guardedSend,
        configurable: true,
        writable: true,
      });
    }
  }
  const cp = require("node:child_process") as Record<string, AnyFn> & {
    ChildProcess?: { prototype: Record<string, unknown> };
  };
  const childPrototype = cp.ChildProcess?.prototype;
  if (childPrototype !== undefined) {
    savedSpawn = Object.getOwnPropertyDescriptor(childPrototype, "spawn");
    const originalSpawn = savedSpawn?.value as AnyFn | undefined;
    if (originalSpawn !== undefined) {
      const guardedSpawn = function (this: unknown, ...args: unknown[]): unknown {
        check("subprocess");
        return originalSpawn.apply(this, args);
      };
      Object.defineProperty(childPrototype, "spawn", {
        value: guardedSpawn,
        configurable: true,
        writable: true,
      });
    }
  }
  const wt = require("node:worker_threads") as Record<string, unknown>;
  savedWorker = Object.getOwnPropertyDescriptor(wt, "Worker");
  const originalWorker = savedWorker?.value as (new (...args: unknown[]) => object) | undefined;
  if (originalWorker !== undefined) {
    const guardedWorker = new Proxy(originalWorker, {
      construct(target, args, newTarget) {
        check("worker thread");
        return Reflect.construct(target, args, newTarget) as object;
      },
    });
    Object.defineProperty(wt, "Worker", {
      value: guardedWorker,
      configurable: true,
      writable: true,
    });
  }
  savedSync = {};
  for (const name of ["spawnSync", "execSync", "execFileSync"]) {
    const originalFn = cp[name];
    if (originalFn === undefined) continue;
    savedSync[name] = originalFn;
    cp[name] = function (this: unknown, ...args: unknown[]): unknown {
      check("subprocess");
      return originalFn.apply(this, args);
    };
  }
  syncBuiltinESMExports();
}

function uninstall(): void {
  if (savedConnect !== undefined) {
    Object.defineProperty(net.Socket.prototype, "connect", savedConnect);
    savedConnect = undefined;
  }
  if (savedFetch !== undefined) {
    Object.defineProperty(globalThis, "fetch", savedFetch);
    savedFetch = undefined;
  }
  if (savedDns !== undefined || savedDnsPromises !== undefined) {
    const require = createRequire(import.meta.url);
    const dns = require("node:dns") as Record<string, unknown> & {
      promises?: Record<string, unknown>;
    };
    for (const [name, fn] of Object.entries(savedDns ?? {})) dns[name] = fn;
    if (dns.promises !== undefined) {
      for (const [name, fn] of Object.entries(savedDnsPromises ?? {})) dns.promises[name] = fn;
    }
    savedDns = undefined;
    savedDnsPromises = undefined;
    if (savedResolver !== undefined || savedResolverPromises !== undefined) {
      const dnsTypes = dns as Record<string, unknown> & {
        Resolver?: { prototype?: Record<string, unknown> };
        promises?: { Resolver?: { prototype?: Record<string, unknown> } };
      };
      if (dnsTypes.Resolver?.prototype !== undefined) {
        for (const [name, fn] of Object.entries(savedResolver ?? {})) {
          dnsTypes.Resolver.prototype[name] = fn;
        }
      }
      if (dnsTypes.promises?.Resolver?.prototype !== undefined) {
        for (const [name, fn] of Object.entries(savedResolverPromises ?? {})) {
          dnsTypes.promises.Resolver.prototype[name] = fn;
        }
      }
      savedResolver = undefined;
      savedResolverPromises = undefined;
    }
  }
  if (savedDgramSend !== undefined) {
    const require = createRequire(import.meta.url);
    const dgram = require("node:dgram") as {
      Socket?: { prototype: Record<string, unknown> };
    };
    const dgramPrototype = dgram.Socket?.prototype;
    if (dgramPrototype !== undefined) {
      Object.defineProperty(dgramPrototype, "send", savedDgramSend);
    }
    savedDgramSend = undefined;
  }
  if (savedSpawn !== undefined) {
    const require = createRequire(import.meta.url);
    const cp = require("node:child_process") as {
      ChildProcess?: { prototype: Record<string, unknown> };
    };
    const childPrototype = cp.ChildProcess?.prototype;
    if (childPrototype !== undefined) {
      Object.defineProperty(childPrototype, "spawn", savedSpawn);
    }
    savedSpawn = undefined;
  }
  if (savedWorker !== undefined) {
    const require = createRequire(import.meta.url);
    const wt = require("node:worker_threads") as Record<string, unknown>;
    Object.defineProperty(wt, "Worker", savedWorker);
    savedWorker = undefined;
  }
  if (savedSync !== undefined) {
    const require = createRequire(import.meta.url);
    const cp = require("node:child_process") as Record<string, unknown>;
    for (const [name, fn] of Object.entries(savedSync)) {
      cp[name] = fn;
    }
    savedSync = undefined;
    syncBuiltinESMExports();
  }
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
