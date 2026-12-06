# Jackline vs its closest competitors

**Date:** 2026-12-02, with AWS Greenlight added 2026-12-05 and AWS Bedrock AgentCore 2026-12-06
**Compared against:** the guarantee spec, [`docs/spec/guarantees.md`](spec/guarantees.md) (G1–G9)
**Method:** source code read directly from each repository (shallow clones, read only, nothing built or run), plus the full papers for CaMeL, FIDES, Progent and ETAS. Detailed notes with file and line references are in [`research_notes/Competitor deep read/`](<https://github.com/fakiolinho/jackline/tree/main/research_notes/Competitor%20deep%20read>).

## Bottom line

**None of the closest competitors does what Jackline promises,** and among the tools a Python team can adopt today, the gaps are the same everywhere:

- **Budgets** are counters checked after spending, or flat estimates. None reserves the worst case before a call. (The ETAS research prototype does, but only inside its own language.)
- **Resume can repeat side effects.** Every competitor either re-runs in-flight calls ("at-least-once") or has no resume at all, so a crash during a payment can pay twice.
- **Nobody tracks data flow** in a product you can install today. It exists only in research systems (CaMeL, FIDES, ETAS) that own the whole agent loop or language.
- **Approvals show the model's own description,** or can be cached and widened for the rest of the run.

**Replay is the one area where competitors are strong** (Nudge, Chidori), so Jackline shouldn't lead with "durable and replayable". It should lead with enforcement, and with the sharpest contrast: **zero duplicate payments on resume.**

**Cloud platforms have entered.** AWS Greenlight (preview, December 2026) checks every tool call an agent makes against rules that are formally proved before they apply. Tool permissions and argument limits are becoming a platform feature. Spend budgets, data-flow labels, crash-safe resume and running outside one cloud are not part of it; see [the section below](#platform-entrants-aws-greenlight).

**For decision D6, the relationship with BAML and Nudge: complement them.** Both could run on top of Jackline as front ends, with Jackline enforcing underneath.

## Feature matrix

✅ enforced · 🟡 partial, advisory or only declared · ❌ absent

| Guarantee | Nudge | BAML (new language) | Chidori | ETAS | CaMeL (research) |
|---|---|---|---|---|---|
| **G1** every effect passes the same checks | 🟡 a few runtime functions, not enforced in the native runtime | 🟡 central IO dispatch, proposed sandbox | ✅ inside its own JS sandbox | ✅ inside its own language | ✅ inside its interpreter |
| **G2** hard budgets, reserved before the call | ❌ not enforced in the default runtime; Python charges after spending | ❌ step and retry limits only, usage reported afterwards | ❌ tracking only | ✅ reserves the whole remaining budget per call | ❌ |
| G2 sub-agent budgets carved from parent | ❌ | ❌ (deadlines do propagate) | ❌ | ✅ nested accounts | ❌ |
| **G3** capabilities that only narrow | 🟡 one tool-name allowlist; empty means allow all | 🟡 proposed IO allow-list | 🟡 allow/ask/deny rules that only tighten | ✅ argument patterns, scopes only narrow | 🟡 policies per tool |
| G3 MCP tool lists pinned | ❌ | ❌ (MCP exists, not pinned) | — | ❌ | — |
| **G4** data-flow labels | ❌ | ❌ | ❌ | 🟡 `Untrusted`/`Secret` types, model output not auto-labelled | ✅ |
| **G5** approvals bound to the exact action | ❌ reviewer sees the model's summary | ❌ | 🟡 rendered by the runtime, but cached and widenable to "all further" | 🟡 ordering proven; input-hash binding designed, not proven | 🟡 asks the user on violation |
| **G6** write-ahead, tamper-evident journal | 🟡 recorded after the effect, no hash chain | 🟡 in-memory journal; durability PR stalled | 🟡 write-ahead only in strict modes; default is best-effort; no hash chain | 🟡 explicit checkpoints | ❌ |
| **G7** replay with zero real calls, fails on divergence | ✅ strongest part | 🟡 recordings you can query | ✅ strong; missing calls run live unless strict | ❌ not implemented | ❌ |
| **G8** no duplicated side effects on resume | ❌ crash between effect and record repeats it | ❌ at-least-once by design | ❌ at-least-once by design | 🟡 design forbids retrying unknown writes | ❌ |
| **G9** changed code detected on resume | ❌ no versions in the trace | 🟡 refuses on code-hash mismatch, but only in the stalled PR | ✅ source fingerprint, opt-in override | ✅ refuses on code mismatch | — |
| Runs inside Python/TypeScript | 🟡 compiles to them | 🟡 generated clients | ❌ HTTP SDKs only | ❌ own language | 🟡 Python research code |

## Each competitor in one paragraph

**Nudge** ([repo](https://github.com/NekomyaDev/nudge)). Advertises itself as a "typed, replayable, budget-aware language for LLM agents", but its headline claims go further than its code. Budgets aren't enforced in its default runtime, the Python runtime charges after spending, and the TypeScript one charges a flat $0.001 per call. Permissions are one allowlist that allows everything when empty. Approvals show the reviewer a model-written summary. Its replay is solid and close to Jackline's design. It is essentially one person (246 of about 250 human commits), with 20 stars, and its licence changed from MIT to proprietary to Apache-2.0 in two months. Its generated Python sends every effect through a handful of runtime functions, so a Jackline-backed runtime could run Nudge programs unmodified.

**BAML** ([repo](https://github.com/boundaryml/baml)). The large download numbers are almost all the old version, now in maintenance. The agent features (agent loop, MCP, a journal, recordings, green threads) are in a new, pre-release language. It has deadlines and retry limits, but no token, money or context budgets. It has no data-flow labels or approvals, and neither is on the roadmap. Its durability pull request is a stalled draft that snapshots the VM and admits effects can run more than once. A proposed sandbox would gate every external call inside BAML programs, which is stronger than Jackline can be as a library. BoundaryML earns from its hosted monitoring and is considering a hosted "effect proxy for idempotency, policy, secrets, and unified billing". That's close to Jackline's commercial idea, so it is a complement now and could become a competitor.

**Chidori** (ThousandBirdsInc). One Rust binary with its own JavaScript engine; agents must be written in TypeScript, and its Python and TypeScript SDKs are HTTP clients only. "Byte-for-byte replay" is a per-call journal plus a fixed clock and seeded randomness, and it is genuinely strong: zero-token replay, a `verify` command for CI, resume from any point. But its own code says in-flight calls re-run after a crash "by design (at-least-once)", with no idempotency keys or in-doubt state. Budgets are advisory, there are no data-flow labels, and approvals can be widened to "all further" calls. It has 1,373 stars but one main contributor, and commits dropped from about 60 a month to 3.

**ETAS** (arXiv 2607.17780, plus a public `etas-project` codebase). A large research prototype (about 837k lines of Rust, one author) in its own language, with no Python embedding. It independently reaches several of Jackline's design choices: hard budgets, `Untrusted` and `Secret` types, approvals tied to an input hash, and a rule never to retry an unknown write on resume. Its proofs cover the order of operations, not arguments or data flow, and aren't machine-checked. The headline "67.8% fewer tokens" comes from 12 synthetic workflows and one model; the repo's own live test of the lossy part measured 4.46%. It is worth citing as related work, but not something a Python team can adopt.

**CaMeL** (arXiv 2503.18813, Google DeepMind and others) **with FIDES and Progent.** The strongest research on stopping prompt injection by design. CaMeL runs the agent's plan in its own Python interpreter, so it sees every branch; FIDES owns the agent loop. Both are research code, not products. Two lessons changed Jackline's spec (see below). Also, CaMeL's released policies contain bugs: one check is inverted, and another checks the wrong argument. That is evidence that hand-written Python policies are error-prone and that Jackline's policies need a declarative, checkable core.

## Platform entrants: AWS Greenlight

**Added 2026-12-05,** from AWS's announcement (1 December 2026), InfoQ's coverage (4 December) and the Dogwood repository. AWS's own product and limitations pages weren't read, so check details there.

**What it is.** Greenlight drafts rules for an agent's tool calls from its tool schemas and recorded traces. A person approves the rule set, and automated reasoning checks properties of the rules (each comes back Verified, Not verified or Inconclusive). The approved rules are then enforced before every action, outside the agent, in Amazon Bedrock AgentCore Gateway or Strands Box. It extends AgentCore Policy, which already authorized tool calls with Cedar. Rules are written in Dogwood, an open-source (Apache-2.0) extension of Cedar. Dogwood adds conditions over earlier calls in the same session ("an approval within the last hour"), with counts and sums over a window of 24 hours by default. Greenlight is in preview in seven AWS regions; pricing isn't published.

| | Greenlight | Jackline |
|---|---|---|
| Tool allow-lists and argument limits | ✅ with formal checks of the rules | ✅ gateway policy (W4), no formal checks |
| Conditions over earlier calls in a session | ✅ Dogwood, 24-hour window by default | ❌ |
| Spend budgets on model calls, reserved before the call (G2) | ❌ not described | ✅ nested scopes, shared across gateways |
| Data-flow labels against prompt injection (G4) | ❌ not described | ✅ library per value; gateway per context |
| Approvals | Of the rule set, before it applies | Of each action, bound to its arguments (G5, library) |
| Write-ahead journal and safe resume (G6, G8) | ❌ not described | ✅ library |
| Replay | Recorded calls, to test rules before enabling them | Whole runs, as offline tests in CI (G7) |
| Where it runs | AWS's gateway and sandbox | Any cloud and provider, as a library or a gateway |

**Where it is weaker.** It checks each action against rules over the action's arguments and the session's history, not against where the data came from. A tool's input is treated as "any value of its type", so a call whose arguments an injected instruction chose looks the same as one the user asked for. An early independent review found that a "never more than $500" refund rule didn't stop a second refund of the same order.

**What it means.** Tool permissions alone are becoming a commodity on the big platforms, with formal checks Jackline doesn't have. Jackline's distinct ground is the combination: hard spend budgets, data-flow labels, crash-safe execution and portability across clouds and providers. Dogwood being open source is an opening, not only a threat: the [Dogwood interop assessment](spec/dogwood-interop.md) looks at whether Jackline should read Dogwood rules.

## Platform entrants: AWS Bedrock AgentCore

**Added 2026-12-06,** from AWS's documentation, announcements and blog posts (sources below). The August announcement's text was read through search summaries, not in full, and nothing here was tried, so check details in AWS's docs.

**What it is.** AgentCore is AWS's managed platform for running agents: a runtime, a gateway in front of tools, identity, memory and observability. Four parts overlap with Jackline:

- **Policy** (generally available March 2026): Cedar rules checked before each tool call that goes through AgentCore Gateway. It denies by default, can use OAuth claims and tool inputs, and can be written in natural language and turned into Cedar.
- **Temporal policies** (August 2026): Dogwood rules over sequences of actions, such as prerequisites, ordering, human approval steps and session budgets over values in tool calls (AWS's example caps a session's total trades at $60,000). The gateway also rate-limits tokens, requests and connection time per user, across tools and models.
- **Egress:** domain allow-lists for agents in a VPC, through AWS Network Firewall.
- **Limits and audit:** caps on a harness's iterations and timeout; traces in CloudWatch; control- and data-plane events in CloudTrail.

| | AgentCore | Jackline |
|---|---|---|
| Tool allow-lists and argument conditions | ✅ Cedar, identity-aware, analysable | ✅ gateway policy (W4), shell command classes planned (0.3.0) |
| Conditions over a session's earlier actions | ✅ temporal policies (Dogwood) | ❌ |
| Budgets on model spend in dollars, reserved before each call | ❌ token rate limits per user, not dollar budgets | ✅ nested scopes, shared across gateways; time per run |
| Data-flow labels against prompt injection | ❌ not described | ✅ library per value; gateway per context |
| Network egress control for the agent's own traffic | ✅ Network Firewall in a VPC | ✅ egress proxy (0.4.0), with a sandbox recipe |
| Audit | CloudWatch and CloudTrail, kept by AWS | Hash-chained journal with signed run heads, `verify`, offline replay, evidence export |
| Trying rules before enforcing | Not described for budgets | Shadow mode on real traffic, with a report of what it would have stopped |
| Where it runs | AWS's gateway, runtime and VPC | Any cloud and provider, self-hosted, as a library or a gateway |

**What it means.** AgentCore covers per-call tool permissions, session rules and egress as managed AWS services, and its policies can use identity and be analysed formally. Jackline's distinct ground is unchanged: dollar budgets reserved before every model call on nested scopes, data-flow labels, a record that can be verified without trusting the operator, shadow mode, and running outside one cloud with any provider. Its egress proxy arrived in 0.4.0, and reading Dogwood rules is assessed in the [Dogwood interop assessment](spec/dogwood-interop.md).

## What changed in the spec (draft 0.2)

1. **Data flow (G4) now uses labelled handles.** The CaMeL read found a real hole. As a library, Jackline can't see host Python, so labels would be lost on any string operation, and a call like `if "refund" in answer: issue_refund(100)` would pass even though the attacker decided it. Results now come back as opaque handles, readable only through a journaled `reveal()`. Every reveal raises a run-level context label, and every tool call carries it, whether the model or the host issued it.
2. **Honest numbers for what strict labels cost.** FIDES measured almost exactly Jackline's design on AgentDojo: 41–45% of tasks solved against 79–83% undefended. The spec's earlier comparison to CaMeL's 77% wasn't like-for-like, because CaMeL measured with its policies switched off, and they would have fired on 27–53% of solved tasks.
3. **Confidentiality is "explicit secrecy".** Leaks through which calls happen, their order, refusals or timing are not covered. New non-guarantees N9 (implicit flows) and N10 (label correctness) say so.
4. **"Approve all similar calls" counts as widening a permission** (from Chidori).
5. **Replay always fails on a call missing from the journal,** and mocked effects in tests pass the same checks and are journaled (from Chidori and ETAS).
6. **In-doubt effects are resolved with a `committed` / `not_committed` / `unknown` receipt** for a stored request fingerprint (from ETAS and Nudge).
7. **D2 sharpened:** handles and context labels now, FIDES-style hide-and-quarantine next, CaMeL-style code plans optionally after that.

## Ideas to borrow

| Idea | From | Where it fits |
|---|---|---|
| Publish the journal format as an open, versioned spec with a validator, conformance tests and an export to Nudge's trace format | Nudge | G6, G7 |
| Golden test fixtures for the payload hash across Rust, Python and TypeScript | Nudge | G7 |
| Replay a recorded run under a changed policy ("what would this policy have refused?") | Nudge | G4, G7 |
| Hybrid replay: recorded LLM answers with live read-only tools | Nudge | G7 |
| Refuse models with no price entry when a money budget is set; separate cap on retry spend | Nudge | G2 |
| Separate delete permission from write; optional "only if still at version X" condition on a capability | Nudge | G3 |
| Hash payloads before redacting secrets from the journal | Nudge | G6, G7 |
| A `RetrySafety {Safe, Unknown, Unsafe}` field on every error | BAML | G8 |
| An inspectable "spec" call object: build the request, call, parse | BAML | API design |
| Turning a recorded failure into a test with one command | BAML, Chidori | G7 |
| Schema-aligned parsing of model output and tool arguments | BAML | typed calls |
| A `verify` command for CI; resume up to a chosen call; retry only the failed call | Chidori | G7, G8 |
| OpenTelemetry spans linked to replayable runs | Chidori | tracing |
| Ordering rules checked by a runtime monitor ("approval before apply") | ETAS | G5 |
| A later best-effort `jackline check` lint over Python agent code | ETAS | N1 |
| Refuse agent loops that have no budget | ETAS | G2 |
| Encrypt journals and checkpoints at rest | ETAS | G6 |
| Labels with named sources and permitted readers, per field of structured results | CaMeL, FIDES | G4 |
| A declarative policy core that can be compared mechanically, so "widening" is decidable | Progent | G3, G4 |

## Recommendations

1. **Lead with enforcement, not durability.** Chidori and Nudge already own "replayable". Jackline's message is budgets, permissions, data-flow rules and action-bound approvals, with "zero duplicate payments on resume" as the demo.
2. **D6: complement BAML and Nudge rather than compete.** The cheapest first integration is an adapter for BAML's current version: BAML builds the request, Jackline runs and checks it, BAML parses the result. Nudge's generated Python could run on a Jackline-backed runtime. Both turn potential rivals into distribution.
3. **Watch BoundaryML.** If it ships its sandbox and a hosted effect proxy, it moves onto Jackline's ground. Python-first users who don't want a new language, and the data-flow and approval guarantees nobody else has, are where Jackline stays distinct.
4. **Don't sell tool permissions on their own.** After AWS Greenlight, allow-lists and argument limits are a platform feature with formal checks. Sell them as part of the combination (budgets, data-flow labels, safe resume, any cloud), and consider reading Dogwood rules so teams write them once.
5. **Benchmark honestly.** Compare against FIDES's taint-tracking baseline, which is like-for-like for G4, and report approvals per solved task alongside attack success.

## Sources

- Nudge: [github.com/NekomyaDev/nudge](https://github.com/NekomyaDev/nudge), [launch post](https://dev.to/nekomyadev/i-got-tired-of-parsing-llm-output-by-hand-so-i-wrote-a-programming-language-for-agents-1a9g)
- BAML: [github.com/boundaryml/baml](https://github.com/boundaryml/baml), [docs](https://docs.boundaryml.com)
- Chidori: ThousandBirdsInc on GitHub
- ETAS: [arXiv 2607.17780](https://arxiv.org/abs/2607.17780)
- AWS Bedrock AgentCore: [Policy (docs)](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/policy.html), [Policy generally available](https://aws.amazon.com/about-aws/whats-new/2026/03/policy-amazon-bedrock-agentcore-generally-available), [why Cedar](https://aws.amazon.com/blogs/security/why-policy-in-amazon-bedrock-agentcore-chose-cedar-for-securing-agentic-workflows/), [Policy and Lambda interceptors](https://aws.amazon.com/blogs/machine-learning/secure-ai-agents-with-policy-and-lambda-interceptors-in-amazon-bedrock-agentcore-gateway/), [behaviours and cost beyond a single action](https://aws.amazon.com/blogs/machine-learning/control-agent-behaviors-and-cost-beyond-a-single-action-new-capabilities-in-amazon-bedrock-agentcore/), [temporal policies](https://aws.amazon.com/blogs/machine-learning/securing-ai-agents-with-temporal-policies-in-amazon-bedrock-agentcore/), [domain control](https://aws.amazon.com/blogs/machine-learning/control-which-domains-your-ai-agents-can-access/), [harness operations](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/harness-operations.html)
- AWS Greenlight: [AWS announcement](https://aws.amazon.com/about-aws/whats-new/2026/12/aws-greenlight-preview/), [InfoQ](https://www.infoq.com/news/2026/12/aws-greenlight-agents/) · Dogwood: [github.com/dogwood-policy/dogwood](https://github.com/dogwood-policy/dogwood/), [docs](https://dogwood-policy.github.io/dogwood/)
- CaMeL: [arXiv 2503.18813](https://arxiv.org/abs/2503.18813) · FIDES: [arXiv 2505.23643](https://arxiv.org/abs/2505.23643) · Progent: [arXiv 2504.11703](https://arxiv.org/abs/2504.11703)
