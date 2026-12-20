# Reading Dogwood rules in Jackline (assessment)

**Status:** Assessment, 2026-12-05. Nothing here is built.
**Decision (2026-12-20):** not adopted. Jackline keeps one native TOML policy model: shell-command classes, labels, exact-call approvals, shadow-mode accounting and provider-stream tool rewriting are first-class there (see [Writing gateway policies](../guides/policy.md)). A Cedar/Dogwood front end is left as a future integration only if a design partner needs AWS policy portability; the assessment below is kept for that decision.
**Question:** should Jackline read tool rules written in Dogwood, the open-source policy language AWS Greenlight and AgentCore Policy use, so teams write their rules once and enforce them on AWS and through Jackline?
**Read:** the Dogwood repository README, its `Cargo.toml` and language crate README, and the docs site's landing page and guide to temporal expressions. Not read: the formal specification, the API guide, the CLI and provider chapters, the licence file itself and the changelog. Anything below marked *unverified* needs checking against those before building.

## What Dogwood is

- **A Rust library under Apache-2.0** (compatible with Jackline's MIT licence), workspace version 1.2.1, with WebAssembly and Python bindings and a Lean 4 formal specification. Whether it is published on crates.io is *unverified*; the README installs it from Git.
- **An embeddable, stateful authorizer.** Rules are parsed, lowered to Cedar and validated, then an `Authorizer` takes one event at a time (`Event::builder(action, kind)` with a timestamp, principal, resource and fields) and returns Allow or Deny with the rules that decided. It folds each event into a session history. The default history store is in memory, unbounded and lost on restart; a different store can be plugged in through a `TemporalEngine` trait.
- **Cedar plus time.** A tool call is a Cedar action, its arguments are `context.input.*`, and its result is `output.*` on a separate `response` event. Temporal conditions (`formerly within 1h`, `previous within`, `since within`) and windowed `count` and `sum` express rules like "only after an approval in the last hour" or "no more than $200 transferred in a day". Windows are capped at 24 hours unless the schema raises the cap. There is no `min`, `max` or average, and arithmetic is experimental.
- **Tool schemas from MCP.** Action schemas can be generated from an MCP tool manifest (an optional feature).
- **Its own warning:** the reference interpreter is "NOT intended for production use" and not meant to be used directly as an authorization engine. Its README also leaves to the caller: checking event timestamps, binding the principal, audit logging and isolating tenants. Its optional "providers" can make network calls without host validation, and their scripts run without CPU or memory limits by default.
- **Nothing about labels, data provenance or cost.** Budget-like rules are possible with `sum`, but there is no cost accounting.

## How it would fit

Jackline would use Dogwood **for what it is good at, rules over a tool call's arguments and the session's history**, and keep its own budgets and data-flow labels, which Dogwood doesn't have. Concretely, in the gateway's policy check (W4):

1. **Load Dogwood rules** alongside, or instead of, a named Jackline policy's `allow_tools` and argument constraints: `[policy.support] dogwood = "rules/support.dw"` plus the tool schema (Cedar schema or MCP manifest).
2. **Turn each tool call into a Dogwood event.** When the gateway holds a complete tool call back (as it does today), it builds a `request` event: the action from the tool's name, `context.input` from its arguments, the principal from the scope (`platform/org:12/store:345`), the timestamp from the gateway's clock. Tool results the client sends back in the next request become `response` events.
3. **Keep the history in Jackline's journal,** through the `TemporalEngine` trait, instead of Dogwood's in-memory store. This fixes Dogwood's biggest gap for production use: history survives a restart, is bounded by the journal's retention rules, and is recorded.
4. **Expose Jackline's labels to Dogwood rules** as context, for example `context.jackline.labels.contains("untrusted")`. A team could then write "refunds over $100 only when the context is trusted, and at most $500 a day per customer" in one rule. That combination is something neither Greenlight nor Jackline offers today.
5. **A refusal from a Dogwood rule** is handled like any other policy refusal: the call is replaced with a readable refusal in enforce mode and journaled as would-block in shadow mode, naming the Dogwood rule that decided.

Exporting the other way (Jackline policies to Dogwood) is simpler but less useful: Jackline's allow-lists and argument limits map directly to Cedar `permit` and `forbid` rules, while labels and budgets have no equivalent.

## Costs and risks

- **Not production-ready by its own account.** Building on it means depending on a 1.x reference interpreter whose authors advise against using it directly for authorization. Jackline would pin a version, run Dogwood's own conformance examples in CI, and keep it behind an optional Cargo feature, off by default, until it matures.
- **Size and attack surface.** It brings Cedar, a parser and a scripting engine (Rhai) for providers. Jackline would build it without the `net` and provider features, so rules can't make network calls or run unbounded scripts.
- **Semantics drift.** Greenlight's own enforcement, for example rounding amounts to four decimals and its exact history window, may differ from the open interpreter's. "Write once, enforce on both" needs a shared test suite to be true, not just a shared language.
- **History cost.** Temporal rules need every tool call and result of a session. The gateway already journals calls, but in `hashed` payload mode it doesn't keep arguments. Dogwood rules would need the arguments they reference stored, at least for the rule's window, which interacts with the privacy settings (W5).
- **Unverified details:** the exact API names and signatures, crates.io availability, evaluation speed (no numbers were published in what was read), and how the README's and the guide's syntax differ in one example.

## Recommendation

**Yes, as an experiment, after the pilot's first phase.** Three steps:

1. **A one-week spike** behind a `dogwood` Cargo feature: evaluate Dogwood rules on the gateway's held tool calls, with history in memory. Measure the added latency per call and check that Dogwood's own example rules behave the same way through Jackline.
2. **If it holds up:** move history into the journal (`TemporalEngine`), expose labels as context, and document "write your tool rules once" with an example that also runs on AgentCore.
3. **Ask a design partner on AWS** whether they would use it before going further. The value is portability, and that only matters to teams that run agents both on and off AWS.

**Not now:** it doesn't help the current pilot, whose agent has read-only tools, and it shouldn't delay the journal-integrity work on the [road to production](../production-readiness.md).
