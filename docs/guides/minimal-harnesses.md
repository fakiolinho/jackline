# Minimal harnesses

Agent harnesses are getting smaller. Microsoft's [Freehand](https://arxiv.org/abs/2612.02442) is an example: it gives a frontier model three things and nothing else:

- one shell tool, with a timeout the model chooses;
- its own conversation history, as a file it can edit;
- a one-line meter after each turn with context size, tokens, cost and time.

Its authors report better results than the providers' own harnesses at about half the cost, and say that permissions and sandboxing belong in the environment, not in the prompt. This page shows what the [gateway](gateway.md) adds to a harness like that, and what it doesn't.

## Point the harness at the gateway

The harness calls the provider in its own format, so no code changes: set its base URL to the gateway and give it a gateway key. For example, with the OpenAI and Anthropic SDKs' usual variables:

```bash
export OPENAI_BASE_URL=http://127.0.0.1:8080/v1
```

```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:8080
```

and set `OPENAI_API_KEY` or `ANTHROPIC_API_KEY` to a gateway key. Send `X-Jackline-Scope` (who the agent works for) and `X-Jackline-Run` (one task) with each request if the harness can add headers; otherwise every call lands in the `default` scope as its own run.

## Budgets: the meter, with limits

A meter shows the model what it has spent. A budget stops it. In `jackline.toml`:

```toml
[meter]
headers = true

[[budget]]
scope = "agents/task:*"
usd = 5.0
steps = 200

[[budget]]
scope = "agents"
usd_per_day = 100.0
```

- **Money and steps are enforced before the call.** In `enforce` mode, a call that could take a task over $5, or past its 200th model call, is refused with a 402 before anything is sent. The worst case is reserved first, so a task can't overshoot by one expensive call.
- **The meter can show the enforced numbers.** With `[meter] headers = true`, each response carries `X-Jackline-Budget-Remaining-Usd` and `X-Jackline-Budget-Remaining-Steps`. A harness can print them in its footer instead of its own estimate.
- **A model-chosen timeout isn't a budget.** A shell command the model gives 24 hours runs in the harness's process; the gateway only sees model calls. Cap wall-clock time in the harness or the sandbox (for example, the container's own timeout).

Put `jackline-gateway describe --scope agents/task:1` in the system prompt, so the model knows its limits instead of finding them by hitting them.

Start in `mode = "shadow"`: nothing is refused, and `jackline-gateway report` shows what the budgets would have stopped.

## A record the agent can't edit

When the model edits its own history, the history is no longer a record of what happened. The gateway's journal is: every request is recorded as it was sent, with its cost, in a hash chain per run. Set `JACKLINE_JOURNAL_KEY` and each run's last entry is signed, so cutting a run short or rewriting it needs the key.

```bash
jackline-gateway verify --config jackline.toml
```

checks every run. By default the journal keeps hashes of prompts and responses, not their text; `payload_mode = "full"` keeps them, redacted first (see [Payloads, redaction and retention](gateway.md#payloads-redaction-and-retention)). With full payloads, `jackline-gateway replay` serves a recorded run back, so a harness change can be tested against yesterday's task without paying for it again.

## The gap: one shell tool

Jackline's tool policy works on tool calls: which tools an agent may call, with which arguments, after reading what kind of data. With a single `bash` tool:

- **Tool policy sees one tool.** `allow_tools = ["bash"]` allows everything the shell can do.
- **The shell can bypass the gateway.** `curl`, `pip install` or `git push` inside a command never pass through it.

Two pieces of work address this, in later releases:

- **Shell command classification** (0.3.0): the gateway reads the command in each shell tool call and classifies it as read-only, a write, a network call, destructive or unknown, so policy can allow `read_only` and `write` and block the rest. It's a careful reading of the command, not a sandbox.
- **An egress proxy** (0.4.0): run the agent in a container whose only way out is the gateway, which allows listed hosts, refuses the rest and journals every connection. See [Egress proxy for sandboxed agents](gateway.md#egress-proxy-for-sandboxed-agents) and the [`examples/sandbox`](https://github.com/fakiolinho/jackline/tree/main/examples/sandbox) recipe.

Whichever you use, run a shell agent in a container or VM with no network except the route to the gateway. The journal then records its model calls and its connections, though not the commands it runs locally.
