# Jackline

A safety line for AI agents. A jackline is the line along a ship's deck that crew clip into, so they can move anywhere without going overboard. Jackline does the same for agents: an embeddable Rust kernel, used from Python first and TypeScript later, that sits between an agent and the outside world.

Every LLM call, tool call, approval and sub-agent that goes through Jackline is:

- **budgeted:** worst-case cost is reserved before each call, so a run can never overspend;
- **permission-checked:** tools can only be used through permissions the agent was given, and permissions can only be narrowed;
- **policy-checked on data flow:** untrusted or secret data can't reach the tools the policy forbids;
- **journaled:** recorded before and after it runs, so runs can be resumed safely, audited and replayed as tests.

> **Status: planning.** No code yet. This repository holds the research and the specification that the code will be built against.

## What's here

| Path | What it is |
|---|---|
| [`docs/spec/guarantees.md`](docs/spec/guarantees.md) | The guarantee specification: what Jackline promises, what it doesn't, and how each promise will be tested. |
| [`docs/spec/python-api.md`](docs/spec/python-api.md) | Draft of the Python API: runs, handles and labels, tools and capabilities, policies, approvals, budgets, resume and replay, with a full example. |
| [`docs/spec/kernel-architecture.md`](docs/spec/kernel-architecture.md) | Draft of the Rust kernel architecture: the effect protocol, call identity, labels, budget ledger, policy engine, journal, bindings, performance targets and the build order for the prototype. |
| [`docs/competitors.md`](docs/competitors.md) | Jackline against its closest competitors (Nudge, BAML, Chidori, ETAS, CaMeL), promise by promise, from reading their source code and papers. |
| [`reports/Kedge language due diligence.md`](<reports/Kedge language due diligence.md>) | Due-diligence report: competitors, demand, feasibility, name check, adoption lessons and research papers. Explains why Jackline is a library first rather than a new language. Written under the earlier working name, "Kedge". |
| [`research_notes/`](research_notes) | The underlying research notes, with sources. |

## Decisions so far

- **Library first.** Developers keep writing agents in Python; a Jackline language comes later only if the library is adopted.
- **Conservative data-flow labels first,** designed so a CaMeL-style planner/quarantine split can be added later.
- **Local SQLite journal first, then Temporal** as the first durable backend.
- **Policy written in Python first,** exportable to a reviewable policy file later.
- **Strict by default,** with a clear explanation for every refusal.
- **Name: Jackline,** replacing the working name "Kedge", which other AI agent projects already use.
- **MIT licence.**

## Open questions

- Target customers and business model.
- How Jackline relates to BAML and Nudge.

## Licence

[MIT](LICENSE)
