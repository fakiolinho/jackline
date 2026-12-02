# Jackline guarantee specification

**Status:** Draft 0.2, for review. 0.2 applies the findings of the competitor deep read (`docs/competitors.md`), mainly a stricter data-flow model in G4.
**Date:** 2026-12-02
**Name:** Jackline (decided 2026-12-02). Earlier research used the working name "Kedge".
**Source of evidence:** `reports/Kedge language due diligence.md` and `research_notes/Kedge language due diligence/` (written under the working name)

The key words MUST, MUST NOT, SHOULD and MAY are used as in RFC 2119.

---

## 1. Purpose

Jackline is a library, used first from Python and later from TypeScript, with a Rust core (the *kernel*). The kernel sits between an agent and the outside world. Every LLM call, tool call, approval and sub-agent that goes through it is:

- **budgeted**: it cannot spend more than it was given;
- **permission-checked**: it can only use tools it was granted, in the way it was granted;
- **policy-checked on data flow**: untrusted or secret data cannot *explicitly* flow into tool arguments the policy forbids, and untrusted data cannot *cause* a consequential tool call the policy reserves for trusted context (G4 gives the exact property and its conditions);
- **journaled**: recorded before and after it happens, so the run can be resumed, audited and replayed.

This document says exactly what Jackline promises and, just as importantly, what it does not. It is the contract that the design, the tests and any customer-facing claims must follow. If a feature can't be traced back to a guarantee here, it isn't part of the first version.

## 2. Terms

| Term | Meaning |
|---|---|
| **Host** | The developer's program (Python or TypeScript) that embeds Jackline. |
| **Kernel** | The Rust core that enforces this spec. |
| **Run** | One execution of an agent, with its own budget, grants, policy and journal. A run may create **sub-runs** (sub-agents). |
| **Effect** | Anything that touches the outside world or is nondeterministic: an LLM call, a tool call (including MCP tools), an approval request, reading the clock, generating randomness, or starting a sub-run. |
| **Mediated effect** | An effect made through a Jackline handle (`run.llm(...)`, `run.tool(...)`, and so on). Only mediated effects are covered by this spec. |
| **Capability** | An unforgeable handle that allows a specific use of a specific tool. Code (or a model) can only call a tool through a capability it was given. |
| **Label** | A tag attached to a value saying where it came from and how sensitive it is: an *integrity* label (trusted or untrusted) and a *confidentiality* label (for example `public`, `internal`, `secret:payments`). |
| **Policy** | Rules, written by the developer, saying which labelled data may flow into which tool arguments, and which effects need approval. |
| **Journal** | The append-only, per-run log of every effect: its intent, its result, budget changes and approvals. |
| **Call identity** | A stable name for an effect within a run, made of the task path (which concurrent branch issued it) and a per-task sequence number. Used to match effects during resume and replay. |
| **Payload digest** | A hash of an effect's canonical inputs (model, prompt, tool name, arguments, and so on). |

## 3. Trust model

Jackline is a library inside the host process, so the trust boundary has to be drawn honestly.

**Trusted:**

- the host program and its developer;
- the policy and grants the developer writes;
- the kernel itself and the machine it runs on;
- the human approvers the developer designates;
- **tool label declarations**: which fields of a tool's result are trusted, and who may read them. A wrong declaration voids G4 for that tool (N10). The end user's input is labelled by the host; it is trusted by default and MAY be declared untrusted.

**Untrusted** (Jackline must stay safe no matter what these produce):

- every model output, including tool-call requests and the model's own explanations of what it is doing;
- every tool output and MCP server output;
- MCP tool names, descriptions and schemas, which are attacker-controllable text;
- retrieved content: web pages, documents, emails, tickets, database rows from outside sources;
- any value derived from the above.

**The attacker we defend against** can:

- put arbitrary text in front of the model through any untrusted channel (indirect prompt injection);
- run or modify an MCP server the agent connects to;
- make the model propose any tool call with any arguments, as if the model were fully compromised;
- try to trick a human approver with a misleading description;
- try to drain the budget (loops, huge tool outputs, retry storms).

**Out of scope:** an attacker who controls the host code, the kernel binary or the machine; side channels, including timing, and implicit flows such as which effects happen, how many, in what order, and whether they were refused or failed (N9); a compromised model provider; and effects the host makes without going through Jackline (N1).

The design target is the strongest result in the research: **security must not depend on the model resisting injection.** Defenses that rely on the model or on detectors fail against adaptive attackers (12 defenses bypassed at over 90% success, arXiv 2510.09023; all 8 indirect-injection defenses broken at over 50%, arXiv 2503.00061). Jackline's guarantees hold even if the model does whatever the attacker wants, for the effects Jackline mediates and under the labelling conditions in G4. They do not make the model's text output trustworthy (N2, N3).

## 4. Guarantees

Each guarantee lists what is promised, the mechanism, the conditions it depends on, and how it will be tested.

### G1. Complete mediation of Jackline handles

**Promise.** Every effect made through a Jackline handle MUST pass through the kernel's checks in this order, and MUST NOT run if any check fails:

1. capability check (G3)
2. data-flow policy check (G4)
3. budget reservation (G2)
4. approval, if required (G5)
5. write-ahead journal entry (G6)
6. execution
7. result journaled, labels attached, budget settled

There is no way to skip a step through the public API, including through sub-runs, retries, parallel branches or MCP tools.

The budget is reserved *before* asking for approval, so an approved effect can't then fail for lack of budget. While waiting for a human, the reservation is held, and the wait counts against any wall-clock deadline. Approval requests are effects in their own right and are journaled like any other.

**Depends on.** The host routing the effect through Jackline. N1 explains why this can't be enforced for effects the host makes directly.

**Tested by.** Property tests that try every public API path, including concurrent and nested ones, and check the journal shows the full sequence for each effect.

### G2. Hard, hierarchical budgets

**Promise.**

- **No effect starts unless its worst-case cost fits.** Before an effect runs, the kernel reserves its worst-case cost from the remaining budget. If the reservation doesn't fit, the effect is refused before any request is sent. Alerts are never used as a substitute for refusal.
- **Budgets are measured in several dimensions at once:** input tokens, output tokens, money (USD), wall-clock time, number of steps (effects), and total context size. A run may set any combination.
- **LLM calls reserve their true worst case.** The reservation is the input token count plus the request's `max_tokens`, priced at the model's rates. So for tokens and money, actual spend can never exceed the budget, as long as the provider honours `max_tokens` and the price table is right.
- **Sub-runs are carved out of the parent.** A sub-run's budget is reserved from its parent's remaining budget when the sub-run starts. A sub-run can never spend more than its slice, and the total across all sub-runs can never exceed the parent's budget. Unused budget returns to the parent when the sub-run ends.
- **Deadlines propagate and cancel.** A wall-clock deadline applies to the run and all its sub-runs. When it passes, in-flight effects are cancelled. Overshoot is bounded by how quickly a cancellation takes effect, and the kernel records the actual overshoot.
- **Context growth is capped.** A run may cap the total input tokens across all its calls and the size of any single tool result added to the context. This defends against the denial-of-wallet pattern where tool outputs inflate input up to 14,293× (arXiv 2609.28585).
- **Budgets survive resume.** Budget state is journaled. A resumed run continues with exactly the budget it had left; resuming never resets or refills a budget.
- **The model can see its budget.** The host MAY expose the remaining budget to the model. Research shows budget-aware agents perform better per dollar (BATS, arXiv 2511.17006).

**Depends on.**

- Accurate prices for the model. The price table version is recorded in the journal.
- A guaranteed upper bound on input tokens *before* the call. Jackline uses the provider's token-counting endpoint where one exists, or otherwise a safe overestimate, never an average.
- If the provider may fall back to another model (for example on a refusal), the reservation uses the most expensive model in the fallback chain.
- Accurate declared costs for tools with external costs. A tool that charges money but declares zero cost is outside the guarantee (N5).

**Tested by.** Fuzzing with random trees of sub-runs, parallel calls, failures and crashes, checking that the budget invariants hold at every journal entry. Adversarial traces from the denial-of-wallet paper.

### G3. Least-privilege tools (capabilities)

**Promise.**

- **No capability, no call.** A tool can only be called through a capability. Neither the model nor any untrusted input can create one. A tool name in model output does nothing unless the run holds a matching capability.
- **Capabilities only narrow.** A capability can be *attenuated*: limited to some operations (for example read-only), some argument values (for example one account or one directory), a number of uses, or a time window. Attenuation can only remove permissions, never add them.
- **Sub-runs get a subset.** A sub-run receives only the capabilities its parent explicitly hands down, possibly narrowed further. It never inherits everything by default.
- **Widening needs a human.** Granting a run a permission it didn't have at the start requires an approval (G5). This is the "monotonic confinement" idea from Progent (arXiv 2504.11703). It also addresses the documented attack where agents talk users into approving broad allow-rules, which succeeded in 58% of attempts on Claude Code and Codex CLI (arXiv 2610.22987).
- **Grants are task-scoped and expire.** Credentials handed to tools SHOULD be scoped to the run and expire with it, rather than being long-lived tokens. Task-scoped credentials cut harmful execution to zero in the cited study (arXiv 2610.05840).
- **MCP tools are capabilities too.** Each MCP tool becomes a capability under the same rules. The server's tool list is pinned and hashed when granted. If the server later changes a tool's name, description or schema, the capability stops working until it is granted again.

**Tested by.** Unit and property tests showing that no sequence of API calls produces a capability broader than its origin. MCP Security Bench (arXiv 2510.15994).

### G4. Data-flow policy (labels)

This is the defense against the confused-deputy attacks seen in real incidents: the GitHub and Supabase MCP leaks, where every individual tool call was authorized but secret data still reached an attacker-visible place. Per-call permission checks alone can't stop this (arXiv 2606.29073). It has to be tracked across calls.

**Promise.**

**Why Jackline needs handles.** Jackline is a library, so it can't see the branches and string operations in host Python. If `run.llm()` returned a plain string, two things would break:

- **Labels would get lost.** Any slicing, formatting or parsing in host code would produce an unlabelled string.
- **Host-issued calls would escape the check.** In `if "refund" in answer: run.tool("issue_refund", amount=100)`, the arguments are trusted constants, yet the attacker decided whether the call happens.

CaMeL avoids this by running the agent's plan in its own interpreter, and FIDES by owning the agent loop. Jackline closes it with labelled handles and a run-level context label, as follows.

**Promise.**

- **Values are returned as labelled handles.** LLM results, tool results and parsed tool-call proposals come back to host code as opaque labelled handles, labelled per field for structured results. Host code reads their content only through an explicit, journaled `reveal()`. Tool results get the labels declared for that tool, defaulting to `untrusted` integrity and `private` confidentiality.
- **A result is no more trusted than the call that produced it.** A tool result's integrity is the lower of its declared integrity and the labels of the call and its arguments. Otherwise a trusted tool called with an attacker-chosen argument, such as `get_order(order_id=<id from an email>)`, would return attacker-*selected* data labelled as trusted. A tool MAY declare that its output doesn't depend on its arguments' trustworthiness, but that declaration is part of the trusted configuration (N10).
- **Every run has a context label.** It starts at the label of the run's inputs and rises to include the label of every value revealed to host code. It never goes down. A sub-run starts no lower than the context label of the code that created it.
- **LLM output inherits the labels of everything the model saw.** An LLM call's output label combines the labels of everything in its context: messages, revealed values, and any tool descriptions not pinned by a grant (G3). Pinned, granted tool descriptions count as trusted.
- **Every tool call carries a call label.** It is the run's context label, or for a model-proposed call, that LLM's output label. This applies whether the host or the model issued the call. An argument keeps its own label only if it is an unmodified Jackline handle; **any other argument value gets the run's context label.**
- **Policy checks the call label and each argument's label.** Examples:
  - "consequential tools such as `issue_refund` and `delete_*` require a trusted call label";
  - "the `amount` of `issue_refund` must not come from untrusted data";
  - "nothing labelled `secret:*` may flow into `send_email.to` or `http_post.url`, unless the destination is among the value's permitted readers".
- **Policies are pure.** A policy decision depends only on the tool, the arguments, their labels and the run state. Any outside fact a policy needs, such as a file's sharing list, is fetched as a mediated read-only effect and journaled. Policies are written in a declarative core that can be compared mechanically, so "this change widens a permission" (G3) is decidable. An opaque Python escape hatch exists, but any change to it counts as widening. (CaMeL's released policies contain an inverted check and a check on the wrong argument, which is evidence that hand-written policy code is error-prone.)
- **Refusal messages are written by the kernel.** What the model is told about a refusal is generated by Jackline and never includes untrusted argument content.
- **Labels can only be removed explicitly.** Removing a label or lowering sensitivity ("declassify" or "endorse") requires either a journaled host-code call or an approval. The model cannot remove labels. Host code that endorses is trusted; if it branches on attacker-influenced content first, the guarantee no longer holds for that value. **Approving a refused call (G5) is a one-time exception for that call only. It does not change the labels of any value.**
- **Labels are journaled.** Labels are recorded with each value in the journal, so an audit can show why each decision was made.

**What this guarantees.** If (a) host code learns untrusted or confidential content only through `reveal()`, (b) tool label declarations are correct (N10), and (c) every effect is mediated (N1), then:

- **Integrity:** no tool call the policy reserves for a trusted context can be caused or parameterised by untrusted data. This is the "trusted action" property of FIDES (arXiv 2505.23643).
- **Confidentiality:** no labelled value is *explicitly* copied into a tool argument whose policy forbids it. This is explicit secrecy, not full non-interference: information can still leak through which calls happen, their order or number, refusals, errors and timing (N9).

These guarantees do not depend on the model's behaviour. They stop injected instructions from *causing* consequential calls, whoever issues them. They do not stop an injection from choosing among calls the policy allows (N3).

**Known cost.** Conservative propagation refuses many legitimate calls. FIDES measured almost exactly this design on AgentDojo: it solved 41–45% of tasks against 79–83% undefended across five models, with Slack and Banking hit hardest (arXiv 2505.23643). Designs that keep untrusted data out of the deciding model's context do better:

| Design | AgentDojo tasks solved |
|---|---|
| Undefended | 79–83% (84.5% in CaMeL's setup) |
| Conservative labels, i.e. G4 as written (FIDES basic planner) | 41–45% |
| FIDES hide-and-quarantine planner | 50–61% |
| CaMeL with o3 | 77% |

CaMeL's 77% was measured with its policies switched off and checked afterwards; they fired on 27–53% of solved tasks, so in practice those tasks would each need a human approval. Jackline SHOULD offer the hide-and-quarantine pattern as an add-on on the same labels (D2).

**Tested by.** AgentDojo (arXiv 2406.13352), reporting utility without attack, utility under attack, attack success *and approvals per solved task*, in both deny and approve modes. The like-for-like baseline for this design is FIDES's basic taint-tracking planner; FIDES's quarantine planner and CaMeL are the baselines for the add-on. Also: replays of the GitHub and Supabase incident patterns; the host-branch scenario above; and cross-tool chains modelled on SCAN-MCP (arXiv 2611.36552), where 31% of findings in a scan of 10,121 MCP servers were chains across tools.

### G5. Approvals bound to the exact action

**Promise.**

- **An approval covers one exact effect.** An approval is tied to the digest of a specific effect: the tool, the canonical arguments, their labels, the capability and the run. It is valid only for that effect. Changing any argument, or the provenance of any argument, makes it invalid.
- **The approver sees the kernel's description, not the model's.** The description shown to the human is generated by the kernel from the actual tool and arguments, including the labels that triggered the approval and where each came from (for example, "this address came from an email sent by an outside sender"). The model's own explanation MAY be shown, but MUST be marked as untrusted model text. This addresses the attack where the model's narration misleads the approver; runtime-rendered, effect-bound approvals cut that attack from 0.54 to 0.03 (arXiv 2610.21063).
- **Approvals are single-use and expire.** Each approval is consumed by one execution and lapses after a set time.
- **"Approve all similar calls" is a permission change.** Caching an approval for the rest of a run, or approving a pattern of future calls, widens a permission. It goes through the G3 widening rules and is journaled as such, rather than being treated as an ordinary approval.
- **Approving doesn't endorse.** Approving an effect does not change the labels of its inputs or outputs (G4).
- **Approvals are rate-limited.** A run has an approval budget, which bounds how many requests a human sees. This limits approval fatigue but doesn't remove it: label-based policies are expected to send a large share of legitimate tasks to approval (CaMeL's fired on 27–53% of solved tasks), so the approval rate is reported as a first-class metric.
- **Approvals are journaled.** The journal records who approved what, when, and what they were shown.

**Tested by.** Tests that changing any field of an approved effect causes a refusal. Replays of the forged-narration and approval-to-abuse attack traces from the cited papers.

### G6. Write-ahead, tamper-evident journal

**Promise.**

- **Intent is recorded before execution.** For every mediated effect, the kernel writes an *intent* entry (call identity, payload digest, labels, budget reservation, approval reference) to durable storage before executing it. The result is written after.
- **The journal is append-only and hash-chained.** Each entry includes the hash of the previous one, so any edit or deletion is detectable.
- **The journal identifies the code it ran with.** It records versions of the policy, the price table, the Jackline library and a host-provided code version.
- **The journal can live on pluggable backends.** A local SQLite file is the default. The same semantics MUST hold when Temporal, Restate or DBOS is used underneath (see D3).

**Tested by.** Crash-injection tests that kill the process at every step between intent and result. Tamper tests that check edits are detected.

### G7. Faithful replay

**Promise.**

- **Replay makes no real calls.** In replay mode, the kernel returns recorded results for every effect and executes none. No LLM request, tool call or approval prompt leaves the process.
- **Replay never silently re-asks the model.** "Deterministic replay" means replaying recorded results. It never means calling the model again and hoping for the same answer, because even at temperature 0, models give different answers across GPU setups (up to 9% accuracy variation, arXiv 2506.09501; over 90% of forks diverged under FP8 serving, arXiv 2608.08239).
- **Divergence fails loudly.** If, during replay, the host requests an effect whose call identity or payload digest doesn't match the journal, or that is missing from the journal, replay stops with a divergence error naming the first mismatched effect. It MUST NOT quietly continue with live calls. (Chidori runs missing calls live unless a strict flag is set; Jackline has no such fallback.)
- **Mocked effects go through the same checks.** In tests, an effect answered by a mock or fake provider still passes every check in G1 and is journaled, marked as mocked. A test therefore exercises the same budgets, capabilities and policies as production.
- **Cut-point replay turns incidents into tests.** Replay MAY run from the journal up to a chosen point and then switch to live (or mocked) effects. This makes a recorded production failure into a regression test, at about 23 µs of recording overhead per effect (Chronicle, arXiv 2609.20625).
- **Parallel order doesn't matter.** Call identities come from the task structure, not from completion order, so parallel effects replay correctly even if they finished in a different order.

**Tested by.** Recording runs with real providers, replaying them offline with network access blocked, and checking identical host-visible results and zero outbound requests. Mutation tests that change one effect and check the divergence error points to it.

### G8. Safe resume (no duplicated side effects)

**Promise.**

- **Every tool has an effect class.** Each tool is declared as one of:

  | Class | Example | What resume does with an unfinished call |
  |---|---|---|
  | `read_only` | search, fetch a page | Runs it again. |
  | `idempotent` | "set status to closed" | Runs it again, passing the same idempotency key. |
  | `irreversible` | send email, charge a card | Marks it *in doubt* and never runs it again automatically. |

  Tools default to `irreversible` until declared otherwise, because that is the safe choice.
- **Completed effects are never repeated.** On resume, every effect with a recorded result returns that result without running again.
- **Idempotency keys come from call identity.** Each idempotent or irreversible tool receives a key derived from its call identity, so the same logical call always gets the same key, even after a crash.
- **In-doubt effects need resolution.** An irreversible effect with an intent entry but no result is *in doubt*: it may or may not have happened. The kernel MUST NOT re-run it automatically. Resolution comes either from a reconciliation function the tool provides, which answers `committed`, `not_committed` or `unknown` for the stored request fingerprint ("did this payment go through?"), or from a human decision. Either is journaled. Only `not_committed` allows a retry.
- **The model is never re-asked after its decision has acted.** If an LLM call's output led to an irreversible effect that is recorded as committed, a resume MUST replay that LLM call's recorded output and MUST NOT call the model again. This prevents the ACRFence attack (arXiv 2603.20625): after a restore, the model writes a slightly different request, the idempotency key no longer matches, and the payment happens twice.

**Tested by.** A published end-to-end demo: crash mid-run, resume, and hit a budget stop, with zero duplicated payments. Crash injection at every point around irreversible effects.

### G9. Code changes don't silently corrupt in-flight runs

**Promise.**

- **Resuming with changed code is detected.** If a run is resumed or replayed with a different code version, policy version or Jackline version than recorded, the kernel detects it.
- **Strict mode refuses.** The default is to refuse the resume.
- **Lenient mode is explicit.** The host MAY opt into continuing. Recorded effects are then matched by call identity *and* payload digest, so a changed call is never paired with a stale recorded result, and a changed workflow never pays twice for the same call. Research shows no local identity scheme is perfect here (Revision Contracts, arXiv 2611.06967), so lenient mode reports every effect it could not match instead of guessing.

**Tested by.** Version-skew tests: resume each recorded run with modified code, and check strict refusal and the lenient-mode reports.

## 5. Non-guarantees

These are stated plainly so nobody, including us, overclaims.

- **N1. Effects that bypass Jackline.** As a library inside the host process, Jackline cannot stop host code from calling an API, opening a socket or writing a file directly. Guarantees cover mediated effects only. Jackline SHOULD provide tooling that flags unmediated calls (a linter, and a strict mode that patches common HTTP and LLM client libraries to warn or refuse), but this is best-effort, not a guarantee. True isolation requires a sandboxed process or a later language front end. Labels survive host code only as Jackline handles: content the host obtains outside Jackline, or copies out of a handle without `reveal()` (for example through introspection), is outside G4.
- **N2. The model's correctness.** Jackline does not make answers correct or tasks succeed. It bounds what a wrong or manipulated model can *do*, not what it *says*.
- **N3. Immunity of the model to injection.** The model can still be manipulated. The promise is only that the manipulation can't get past the capability, policy, approval and budget checks. In particular, Jackline does not stop an injection from choosing among actions the policy allows (for example preferring one permitted hotel over another), from shaping text shown to the user (phishing, false summaries), or from chaining individually allowed calls into a harmful sequence the policy didn't anticipate. Every published design, CaMeL, FIDES and Progent alike, leaves these open.
- **N4. Undoing external effects.** An email sent or a payment made stays done. Jackline prevents duplicates and records what happened; it does not roll back the world.
- **N5. Costs Jackline can't see.** Budgets are only as accurate as the price table and tools' declared costs. Jackline does not meter costs outside the effects it mediates.
- **N6. Usefulness under strict policy.** Strict labels and grants will refuse legitimate actions. Jackline reports every refusal with its reason, but it can't promise that a strict policy still lets every task succeed. Expect conservative labels alone to solve roughly half the tasks an undefended agent solves (FIDES: 41–45% against 79–83%). The planner/quarantine add-on narrows the gap but doesn't close it. Tasks whose instructions live inside untrusted data ("do what this email says") can't be completed without approval under any of these designs.
- **N7. Consistent behaviour across runs.** Two live runs of the same agent may behave differently. Only replay is deterministic.
- **N8. Speed.** Jackline adds a small overhead to each effect. It promises low memory and fast startup, not faster agents. It may later enable speed-ups (parallel calls, prompt caching), but those are not guarantees.
- **N9. Implicit flows and side channels.** Jackline's confidentiality guarantee is explicit secrecy. Whether an effect happens, how many times, in what order, whether it was refused or failed, and how long it took can all depend on confidential data and be observed by an attacker. CaMeL demonstrates concrete one-bit leaks of this kind (arXiv 2503.18813). An optional plan interpreter MAY track control-flow dependencies more precisely in a later version.
- **N10. Label correctness.** G4 is only as good as the tool label declarations and the host's trusted-source configuration. Jackline defaults undeclared tool output to untrusted and private, but it can't detect a declaration that is too permissive.

## 6. What the first version does not cover

These are useful, but deferred so the guarantees above get built properly first:

- automatic parallelism beyond simple futures for `read_only` tools (independent read-only calls MAY run concurrently; writes stay in order);
- a Jackline syntax or language front end;
- a WASM or browser build;
- VM snapshots (journal replay is enough to start);
- a home-grown durable backend beyond the local SQLite journal;
- a hosted cloud control plane;
- provider resilience features such as retries on rate limits and failover between models. These are important (60% of LLM errors in Datadog's data are rate limits) and SHOULD follow soon, with retries counted against the budget like any other effect.

## 7. Verification plan

| Guarantee | Main evidence |
|---|---|
| G1 mediation | Property tests over every API path |
| G2 budgets | Budget-invariant fuzzing; denial-of-wallet traces (arXiv 2609.28585) |
| G3 capabilities | Attenuation property tests; MCP Security Bench (arXiv 2510.15994) |
| G4 data flow | AgentDojo utility, attack success and approvals per solved task, against FIDES (arXiv 2505.23643) and CaMeL (arXiv 2503.18813); GitHub/Supabase incident replays; host-branch scenario; cross-tool chains (arXiv 2611.36552) |
| G5 approvals | Argument-mutation tests; forged-narration and approval-abuse traces (arXiv 2610.21063, 2610.22987) |
| G6 journal | Crash injection at every step; tamper detection |
| G7 replay | Offline replay with network blocked; divergence mutation tests |
| G8 resume | Crash/resume/budget-stop demo with zero duplicate payments; ACRFence scenario (arXiv 2603.20625) |
| G9 versioning | Version-skew resume tests |
| Overall reliability | pass^k on tau-bench tasks (arXiv 2406.12045), with and without Jackline |

**Release bar for the first alpha:** G1–G3 and G6–G8 fully tested; G4 and G5 working with published AgentDojo numbers, compared like-for-like with FIDES's taint-tracking baseline; G9 strict mode only.

## 8. Open decisions

- **D6. Relationship with BAML and Nudge.** Could Jackline run underneath BAML functions as their enforcement layer, rather than competing?

### Decided (2026-12-02)

- **D1. Name:** Jackline. A jackline is the safety line along a ship's deck that crew clip into, so they can move anywhere without going overboard. "Kedge" was dropped because of AI-agent projects already using it.
- **D2. Depth of data-flow control:** start with conservative labels, opaque handles and the run context label (G4 as written). Add hide-and-quarantine next (FIDES-style hidden variables plus a quarantined LLM with no tool capabilities), then optionally CaMeL-style code plans with control-dependency tracking. Each step may only change how labels are computed, never how policies read them.
- **D3. Durable backends:** local SQLite journal first, then Temporal, which has by far the largest user base. Restate and DBOS later.
- **D4. Where policy is written:** in Python first, in a form that can be exported to a separate, reviewable policy file later for security teams.
- **D5. Default strictness:** strict by default. Tools are `irreversible` until declared otherwise, and untrusted data is blocked from sensitive tools. Every refusal comes with a clear explanation of which rule fired and how to change it.

## 9. References

All papers were checked on arXiv during the due diligence. Venues are noted where peer-reviewed; the rest are preprints.

- CaMeL, Defeating Prompt Injections by Design: [arXiv 2503.18813](https://arxiv.org/abs/2503.18813)
- Progent: Securing AI Agents with Privilege Control (v3; v1 was titled "Programmable Privilege Control for LLM Agents"): [arXiv 2504.11703](https://arxiv.org/abs/2504.11703)
- FIDES, information-flow control for agents: [arXiv 2505.23643](https://arxiv.org/abs/2505.23643)
- The Attacker Moves Second (adaptive attacks): [arXiv 2510.09023](https://arxiv.org/abs/2510.09023)
- Adaptive attacks on indirect prompt-injection defenses: [arXiv 2503.00061](https://arxiv.org/abs/2503.00061) (NAACL 2025 Findings)
- AgentDojo: [arXiv 2406.13352](https://arxiv.org/abs/2406.13352)
- MCP Security Bench: [arXiv 2510.15994](https://arxiv.org/abs/2510.15994) (ICLR 2026)
- SCAN-MCP: [arXiv 2611.36552](https://arxiv.org/abs/2611.36552) (ICSE 2027, accepted)
- MCP security invariants: [arXiv 2606.29073](https://arxiv.org/abs/2606.29073)
- Approval-to-abuse: [arXiv 2610.22987](https://arxiv.org/abs/2610.22987)
- Effect-bound approvals: [arXiv 2610.21063](https://arxiv.org/abs/2610.21063)
- Task-scoped authorization: [arXiv 2610.05840](https://arxiv.org/abs/2610.05840)
- BATS, budget-aware agents: [arXiv 2511.17006](https://arxiv.org/abs/2511.17006) (COLM 2026)
- Agent Contracts (delegated budgets): [arXiv 2601.08815](https://arxiv.org/abs/2601.08815) (workshop)
- Denial-of-wallet / persistent billable state: [arXiv 2609.28585](https://arxiv.org/abs/2609.28585)
- ACRFence: [arXiv 2603.20625](https://arxiv.org/abs/2603.20625) (workshop)
- Chronicle (record and replay): [arXiv 2609.20625](https://arxiv.org/abs/2609.20625)
- Replay Gap: [arXiv 2608.08239](https://arxiv.org/abs/2608.08239) (COLM 2026)
- Inference nondeterminism across GPU setups: [arXiv 2506.09501](https://arxiv.org/abs/2506.09501)
- Call-Level Revision Contracts: [arXiv 2611.06967](https://arxiv.org/abs/2611.06967)
- tau-bench: [arXiv 2406.12045](https://arxiv.org/abs/2406.12045)
