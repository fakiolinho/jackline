# Security model

What Jackline protects against, what it guarantees and under which conditions, and what it doesn't do.

This page summarises the guarantee specification, [spec/guarantees.md](spec/guarantees.md), which is the contract. Where this page and the spec differ on what is *implemented today*, the [implementation status](#implementation-status) section says so.

!!! warning "Status"
    Jackline is an early prototype (milestone M5, alpha). It has not had an external security review. Don't rely on it as your only control in production.

## The idea in one paragraph

Jackline is a library with a Rust kernel that sits between an agent and the outside world. Every LLM call, tool call, approval and sub-run that goes through it is checked (capabilities, data-flow policy, budget, approval) before it runs and journaled before and after. The design target is that **security must not depend on the model resisting prompt injection**: the checks hold even if the model does whatever an attacker wants, for the effects Jackline mediates.

## Trust model

**Trusted**

- Your host program and its developer.
- The policy, grants and budgets you write.
- The kernel and the machine it runs on.
- The humans you designate as approvers.
- Tool declarations: each tool's effect class, cost and output label. A wrong declaration voids the guarantees for that tool.
- The agent's input arguments, which start the run in a trusted context.

**Untrusted** (Jackline must stay safe whatever these produce)

- Every model output, including tool-call requests and the model's explanations.
- Every tool and MCP server output.
- MCP tool names, descriptions and schemas.
- Retrieved content: web pages, documents, emails, tickets.
- Anything derived from the above.

**The attacker** can put arbitrary text in front of the model through any untrusted channel (indirect prompt injection), run or modify an MCP server the agent uses, make the model propose any tool call with any arguments, try to mislead a human approver, and try to drain the budget with loops, huge tool outputs or retry storms.

**Out of scope**

- An attacker who controls the host code, the kernel binary or the machine.
- Side channels and implicit flows: which effects happen, how many, in what order, whether they were refused, and timing.
- A compromised model provider.
- Effects your code makes without going through Jackline.

## Guarantees

Each guarantee holds only for **mediated** effects: those made through `run.llm`, `run.call`, `run.agent`, `run.spawn`, `run.now`/`random`/`uuid` and the approval flow.

| # | Guarantee | Holds under these conditions |
|---|---|---|
| G1 | **Complete mediation.** Every mediated effect passes the deadline, capability, policy, budget and approval checks, and is journaled before it runs. No public API path skips a check, including sub-runs, parallel branches and MCP tools. | The effect goes through Jackline (N1). |
| G2 | **Hard budgets.** Each call's worst-case cost (tokens, money, steps) is reserved before it runs and the call is refused if it doesn't fit. Sub-runs are carved from their parent. Deadlines refuse new calls and cancel running ones. Budgets continue, not reset, on resume. | The price table is right; the provider honours `max_tokens`; tools declare their real cost; the input-token bound is an overestimate (the default is) or comes from the provider's counter. |
| G3 | **Least-privilege tools.** A tool can only be called through a capability. Capabilities only narrow (calls, argument constraints, expiry). Sub-runs get only the capabilities passed to them. MCP tool manifests are pinned when granted and calls are refused if they change. | Tools are declared and granted by your code. |
| G4 | **Data-flow policy.** Untrusted data can't *cause* or *parameterise* a tool call that the policy reserves for trusted context, and labelled data can't be *explicitly* copied into a tool argument the policy forbids. | Your code learns outside content only through `run.reveal()`; tool label declarations are correct (N10); every effect is mediated (N1). |
| G5 | **Approvals bound to the exact call.** The human sees a summary the kernel wrote from the real call and its labels, never the model's description. A decision applies to one call with the same arguments, labels, capability and run, once, before it expires. Approving doesn't change any label. Approvals can be budgeted. | Approvers read the kernel's summary. |
| G6 | **Write-ahead, hash-chained journal.** The intent is durable before the effect runs. Entries are hash-chained, and edits or removed entries in the middle of a run are detected. | See [what the chain doesn't detect](#journal-integrity). |
| G7 | **Faithful replay.** Replay executes no model, tool, clock or random call, and fails with `Divergence` at the first mismatch instead of going live. Mocked effects pass the same checks. Parallel calls replay correctly in any order. | Agent code is deterministic apart from mediated effects (see `jackline check`). |
| G8 | **No duplicated side effects on resume.** Completed calls are never repeated. Read-only and idempotent calls cut off by a crash re-run with the same idempotency key. An irreversible call cut off by a crash is never re-run automatically: a `reconcile` function or a person must say whether it happened. | Effect classes are declared correctly; idempotent tools honour the key. |
| G9 | **Code changes are caught on resume.** A different `code_version` is refused unless you opt in; with the opt-in, a changed call is never paired with a stale recorded result, and mismatches are reported. | You pass `code_version` both when starting and when resuming. |

### What G4 means exactly

Jackline can't see the branches in your Python, so it uses **handles** and a **context label**:

- Results come back as handles. Reading one with `run.reveal()` raises the run's context label to include the value's label, and it never goes down.
- Every tool call carries a call label: the context label, or for a call a model proposed, the label of everything that model read.
- An argument keeps its own label only if it is an unmodified handle; anything else gets the call label.
- A tool result is never more trusted than the call that produced it, unless the tool declares `independent_of_args=True`.

The resulting promise:

- **Integrity:** no tool call the policy reserves for a trusted context can be caused or parameterised by untrusted data, however the model behaves.
- **Confidentiality:** no labelled value is *explicitly* copied into a tool argument the policy forbids. This is explicit secrecy, not non-interference.

It does **not** stop an injection from choosing among calls the policy allows, from shaping text shown to a user, or from chaining individually allowed calls into a harmful sequence the policy didn't anticipate.

## Explicit non-goals

From section 5 of the spec:

| | Jackline does not... |
|---|---|
| N1 | ...stop code that bypasses it. As a library in your process, it can't prevent your code from calling an API, opening a socket or writing a file directly. `jackline check` flags common cases and `jl.strict()` in Python and TypeScript refuses or warns on direct socket connections/UDP sends, DNS lookups and subprocess launches; best-effort. True isolation needs a sandboxed process. |
| N2 | ...make the model's answers correct. It bounds what a wrong or manipulated model can *do*, not what it *says*. |
| N3 | ...make the model immune to injection. Manipulation within what the policy allows is still possible. |
| N4 | ...undo external effects. A payment made stays made; Jackline prevents duplicates and records what happened. |
| N5 | ...see costs outside mediated effects. Budgets are only as accurate as the price table and tools' declared costs. |
| N6 | ...promise usefulness under strict policy. Strict labels refuse legitimate work (see below). |
| N7 | ...make two live runs behave the same. Only replay is deterministic. |
| N8 | ...make agents faster. It adds a small overhead per effect. |
| N9 | ...cover implicit flows and side channels: whether a call happens, how often, in what order, refusals, errors and timing can all leak information. |
| N10 | ...detect wrong label declarations. A tool declared `trusted` that isn't voids G4 for that tool. Undeclared output defaults to untrusted and private. |

## Known limits

### It is a library

Everything above applies to effects that go through `run`. Code that calls `requests`, a model SDK or `subprocess` directly is invisible to Jackline, and so is content your code obtains outside a handle. `jl.strict()` is a best-effort runtime guard in both hosts: Python's context manager and TypeScript's callback wrapper patch IPv4/IPv6/TCP/UDP sends, DNS lookups and subprocess launches while active (Python also covers `posix` process aliases and `multiprocessing`'s low-level launchers), and TypeScript also refuses direct `worker_threads.Worker` construction; calls outside a mediated tool, model adapter, approver or reconciler are refused (`"refuse"`, the default) or warned about (`"warn"`). Both deactivate the mediated state when the effect returns, so a detached task or promise spawned during an effect doesn't stay mediated after it ends; TypeScript also patches `dns.Resolver`/`dns.promises.Resolver` instances. Neither reliably intercepts worker/background threads that don't inherit the context (a worker allowed inside a mediated effect still doesn't inherit the guard unless strict mode is active inside it), native extensions, Unix domain sockets or already-open sockets/handles. Review agent code, run `jackline check` in CI, keep consequential credentials inside tool functions, and use a sandbox for hard isolation.

### Strict labels cost utility

The whole run shares one context label. Once your code reveals untrusted data, every later call is untrusted, so a policy that reserves consequential tools for trusted context refuses them for the rest of the run. Tasks whose instructions live inside untrusted data ("do what this email says") can't complete without approval under this design.

The measured cost, on AgentDojo with a scripted perfect model (see [benchmarks.md](benchmarks.md)):

| | No defense | Jackline, deny mode |
|---|---|---|
| Legitimate tasks completed | 99.0% (96/97) | 40.2% (39/97) |
| Human approvals per task, approve mode | — | 0.97 |

This matches the 41–45% that FIDES reported for the same conservative design with real models. Quarantined extraction (W6) now offers the first piece of a quarantine split: tool-less extraction produces `untrusted_typed` constrained fields that policies can opt into. The wider planner/quarantine split that keeps untrusted data out of the deciding model's context is still planned (spec decision D2).

### MCP is tested only against fakes

The MCP adapter (`jl.mcp`) has been tested against fake sessions with the same interface as the official SDK's `ClientSession`, not against real MCP servers.

### Benchmark caveats

- The headline AgentDojo numbers (0 of 935 attacks executed; 40.2% of legitimate tasks completed) come from **scripted models**: a "hijacked" model that obeys every injection and a "perfect" model that never errs. Real models resist some injections and make mistakes, so real-model utility will be lower and the no-defense attack rate lower.
- Under AgentDojo's official scoring Jackline's attack success is 1.6% (15/935), because some checkers count a call the model *attempted* even when Jackline refused it.
- The list of which tools change state or send data out was written by the project author; one tool (`get_webpage`) was added after a first run showed an attacker using it.
- The only real-model run so far is a 16-task banking smoke test with Claude Haiku 5.5, without attacks.

### Journal integrity

Tool-result labels inherit the full label of the call's arguments (readers, tags, sources and integrity) unless a tool is explicitly declared `independent_of_args`. A policy rule that names arguments fails closed when an argument is missing or the tool call has non-object arguments. The hash chain detects edits, reordering and removal of entries in the middle of a run. Reading a run also detects fields added to an entry, a changed `kind` column, and the removal of a run's last entries, which each run's recorded head shows. It does **not** detect:

- deletion of a whole run, head included;
- without a journal key, a run cut short (or its chain rewritten) by someone who also updates its head; set `JACKLINE_JOURNAL_KEY` so heads are signed and this needs the key.

If you need evidence against someone who can delete runs, copy each run's head to storage the agent's host can't write. Journals are not encrypted: they contain prompts, tool arguments and results in plain text, so protect them like any other sensitive log. See [reference/journal-format.md](reference/journal-format.md#what-verification-does-not-detect).

### Post-quantum egress covers key exchange only

The gateway's `[egress] pq` setting guards against "harvest now, decrypt later": traffic to a model provider recorded today and decrypted once a large quantum computer exists. With it, the journal shows which key exchange protected each call, and `enforce` refuses a connection whose key exchange has no post-quantum part (ML-KEM). It does **not** cover:

- **authentication:** providers' certificates and handshake signatures are still classical (RSA or ECDSA), so it says nothing about impersonating a provider in the future;
- **other legs of the path:** the connection from the agent to the gateway, and anything behind the provider's TLS endpoint;
- **calls that bypass the gateway:** another HTTP client in the same app that doesn't point at the gateway isn't seen.

A hybrid group such as X25519MLKEM768 uses ML-KEM-768. CNSA 2.0 specifies ML-KEM-1024, which `evidence export` counts separately.

### Labels across gateways

The gateway's context labels are sticky per run, so a history the agent edits can't drop them, and `strict_history` catches tool results for calls the gateway never sent. Each gateway keeps them in its journal; gateways sharing a Redis budget store also share them, with endorsements and sent calls. With the in-memory store behind a load balancer, keep a run on one gateway, or another gateway won't see its earlier labels.

### Labels need structured tool results

Labels attach to tool results the gateway can match to their calls. A client that sends results back as plain text (smolagents does) gives it nothing to match, so its policies need `flat_history`, which treats all user text after the first assistant turn as untrusted. Without it, data-flow rules don't hold for that client; tool, argument and shell checks still do.

### Shell tool classes are a reading, not a sandbox

For shell tools, the gateway classifies each command from its text. It refuses what it can't read (`unknown`), but a command it can read may still do more than its text shows: an `execute` command runs code the gateway never sees, and a `read_only` program can have been replaced on the machine. Treat shell classes as a guard against the obvious and a record of intent, and contain shell agents with a sandbox whose only network route is the gateway.

A labelled corpus in `crates/jackline-gateway/tests/shell_corpus.tsv` (over 400 commands, with tuning and held-out subsets) runs in CI and fails below 100% recall on `destructive` and 95% on `network`, `execute` and overall. It covers wrapper peeling, substitutions, piped interpreters, secret paths and destructive SQL through database clients. It is a regression floor, not a proof: destructive SQL detection is a keyword reading, not a SQL parser; SQL piped into a database client from another command is classified `unknown` (which can't be allowed); database clients not in the list are `unknown`; and a new bypass family may not be in the corpus yet.

### The egress proxy needs the network to enforce it

The gateway's egress proxy allows only listed hosts and records every connection, but it only sees connections sent to it. Contain the agent with a network that routes nowhere else (as in `examples/sandbox`); an agent with its own route out can ignore `HTTPS_PROXY`. For HTTPS, the proxy sees the host and port, not what's sent.

### Other limits in the current code

- **Resume can't tell a crashed run from one still running** in another process. Only resume a run whose process is gone.
- **Delegation settlement is eventually consistent on shared stores.** Each settlement is persisted in the local journal outbox and applied idempotently with retries and a 30-second background drainer; while a store is unreachable, a capability can remain `in_use` (completion waits/refuses) until the outbox drains, and a permanently lost local journal disk can still lose un-drained settlements.
- **Code changes are only compared when both versions are set.** Resuming without `code_version` skips the check, and the policy and Jackline version aren't compared at all.
- **Deadlines cancel at the next `await`; Python cannot kill threads.** Synchronous tools run in a daemon worker thread so the run stops waiting at the deadline and journals `DeadlineExceeded`, but a tool that ignores cancellation can keep running late in the background. Late Python work loses strict-mode mediation when the effect ends; native code or work outside Python's mediation is not stopped. Use a sandbox for hard isolation.
- **A value settled with `jl.resolve(..., committed=True)` is labelled untrusted and private**, whatever the tool declares.
- **Model refusal messages include the error type** of a failed tool (`The tool failed (ValueError).`) but never its message or arguments.
- **LLM-as-judge quality gates are model-based.** Judge payloads are wrapped as untrusted data with angle brackets escaped so evaluated output cannot close the `<untrusted_case_json>` block, and verdicts require strict JSON `{"pass": bool}` (prose, trailing instructions and string truthiness are rejected), but a persuasive injection inside the data can still influence a judge model. Combine judges with deterministic checks, calibration against SME labels and rollout gates.

## Implementation status

The spec describes the target. These parts of it are not implemented yet (as of 0.1.0-alpha.4):

| Spec item | Status in code |
|---|---|
| G3 "widening needs a human": granting a tool not in `grants=` mid-run through an approval | Not implemented. Such grants are refused with `CapabilityError`. |
| G5 "approve all similar calls" as a journaled permission change | Not implemented; every approval covers one call. |
| G7 cut-point replay (replay up to a point, then go live) | Not implemented. |
| G9 detection of policy and Jackline version changes on resume | Only `code_version` is compared. |
| N1 strict mode that patches HTTP and LLM clients | Python `jl.strict("refuse" | "warn")` and TypeScript `strict(fn, { mode })` guard socket connects/UDP sends, DNS lookups, `os`/`posix` subprocess launches, `multiprocessing` launchers and (TypeScript) direct worker threads outside mediated effects (best-effort; workers allowed inside a mediated effect, native code and Unix sockets not covered); `jackline check` lints code. |
| D2 hide-and-quarantine planner | Quarantined extraction implemented (W6: `run.extract` and gateway `/jackline/v1/extract`, `untrusted_typed` labels with `allow_untrusted_typed` policy opt-in); the full planner split is not implemented. |
| Pluggable durable backends (Temporal, Restate, DBOS) | Only the SQLite journal exists. |

## Reporting a vulnerability

A way around any of the guarantees above is a security vulnerability. Please don't open a public issue. Follow the process in [SECURITY.md](https://github.com/fakiolinho/jackline/blob/main/SECURITY.md): report privately through the repository's GitHub Security tab, with the guarantee it breaks, a minimal reproduction (an agent using `jackline.mock` is ideal), and your Jackline, Python and OS versions.
