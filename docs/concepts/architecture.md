# Architecture

Jackline keeps one enforcement model (budgets, capabilities, labels, approvals and a hash-chained journal) across an embeddable library and an HTTP gateway. This page describes the current module boundaries, the invariants each layer owns, and the refactoring guardrails for future work.

## Crates and packages

| Component | Responsibility | Notes |
|---|---|---|
| `crates/jackline-core` | Sans-IO kernel: canonical entries, hash chain, budget ledger, labels, policy checks, effect protocol, replay/resume. | No I/O, clocks, randomness or `unsafe` (`forbid(unsafe_code)`). Hosts execute effects. |
| `crates/jackline-policy` | Pure label algebra, declarative rules and W6 extraction schemas. | Shared by the kernel and the gateway's extraction route; no I/O. |
| `crates/jackline-budget` | Hard budget ledger and carving for sub-runs. | Saturating arithmetic; rejects overflow instead of wrapping. |
| `crates/jackline-journal` | SQLite store for kernel runs in journal format 1. | Busy timeout, verified hash chains, signed run heads. |
| `crates/jackline-bindings` | Shared JSON <-> kernel option/value conversion for both FFI bindings. | Pure safe Rust (`forbid(unsafe_code)`), internal crate; keeps budget/price/cost/usage/input-ref validation identical in Python and Node. |
| `crates/jackline-py`, `crates/jackline-node` | Thin FFI bindings (`PyO3`, `napi-rs`). | Only place where `unsafe`/generated FFI code lives. |
| `crates/jackline-gateway` | HTTP gateway, egress proxy, admin API, approvals, policy lifecycle, OTel export, gateway journal extensions. | Runs the kernel's journal format; separate HTTP provider adapters and tool-call gate (W4). |
| `python/jackline` | Python SDK and CLI (`jackline`, `dev`, `init`, `gate`, evals, annotations, DevTools). | Security decisions stay in Rust; Python orchestrates I/O and local tools. |
| `typescript/src` | TypeScript SDK with the same exported surface and protocol as Python. | Feature parity enforced by tests. |

## Boundaries and invariants

- **Kernel vs. host.** `jackline-core` decides and journals; Python/TypeScript/HTTP hosts execute. New effects must go through propose → complete and keep decisions deterministic (no clocks, randomness or unordered iteration in decisions).
- **One journal format.** Gateway calls are `gateway_call` intents/results in the same `entries`/`heads` format as the library. Gateway-only tables (payloads, erasures, approvals, labels, controls) live beside it; readers and the CLI understand both.
- **Labels are monotonic.** Values only become more restricted unless explicitly endorsed/declassified. Tool output inherits the full argument label (readers/tags/sources/integrity) unless the tool is declared `independent_of_args`.
- **Fail closed.** Unknown endpoints, malformed bodies, missing policy arguments, unavailable stores (with `on_error = "closed"`, the default), missing webhook secrets, stale OIDC keys past grace and tampered journals refuse rather than forward.
- **One policy model.** The library policy is the native TOML/JSON rule model. The gateway has its own coarse context-policy implementation (W4) because it sees requests/responses rather than individual tool calls; it must keep the same rule semantics and is covered by policy/conformance tests.
- **Secrets stay server-side.** DevTools and the gateway preview never send admin/provider keys to the browser; `*_FILE` secrets use the same loader everywhere.

## Current structure: known rough edges

The security and architecture review identified these maintainability risks, to be paid down incrementally rather than by a big-bang rewrite:

1. **Large modules.** `crates/jackline-gateway/src/server.rs` (~5.1k lines) still contains a long `proxy()` function; admin, approvals, hold and key-management handlers now live in `server/admin.rs` (~1.2k). `journal.rs` (~3.5k), `shell.rs` (~1.9k), `cli.py` (~1.9k) and `python/jackline/devtools.py` (~1.7k, loading its drawer script and HTML UI from `devtools_embed.js` / `devtools_ui.html` assets instead of Python string literals) are similarly dense. Target: extract request-parsing, policy-check and response-rewrite phases of `proxy()` into modules with typed inputs.
2. **Two policy engines; shared matching and binding conversion.** Gateway policy rules and kernel policy rules are separate implementations, but both use `jackline_policy::glob` for label/tool patterns, and the Python and Node bindings share JSON<->kernel option/value conversion through `jackline-bindings`; remaining host protocol glue stays thin in each binding. Keep both policy implementations covered by shared test vectors until a common core can be extracted.
3. **Blocking calls in async paths.** Gateway async handlers call synchronous SQLite (`std::sync::Mutex`) and some Redis/Postgres settlements run detached. Keep transactions short, avoid holding locks across awaits, and move hot journal paths to `spawn_blocking` or a dedicated writer task if throughput matters.
4. **Duplicated journal helpers.** `jackline-gateway/src/journal.rs` duplicates small parts of `jackline-journal` (verification/field checks). Keep format-version tests pinned in both; prefer moving shared verification into `jackline-core`/`jackline-journal` when the next format change happens.
5. **CI hardening.** Actions should eventually be pinned by commit SHA; Windows Rust tests and fuzz findings should be part of the required gate rather than advisory; release smoke checks should be blocking for all published platform packages.

## Refactoring guardrails

- Keep public Python/TypeScript APIs and journal format 1 compatible; additive changes only, with freeze tests passing.
- Split by seam with tests first: pure helpers out of monolithic functions, then move callers. Avoid mixing behavior changes with mechanical moves in one change.
- Security fixes always include a regression test that fails without the fix, and docs are updated in the same change.
