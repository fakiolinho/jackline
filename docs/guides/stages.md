# One line across local dev, production and postmortem

Jackline uses the same native TOML policy/budget model, journal format and
OpenInference span stream in every stage. You do not maintain a separate weak
local policy and a stronger production policy, and the trace that helps you
develop is the same trace you inspect after an incident.

## 1. Local development: iterate with guardrails on

Run the agent under real policy and budget checks with local tracing enabled:

```python
import jackline as jl

cfg = jl.gateway_config.load("jackline.toml", scope="agents/task:1")
result = await jl.start(
    agent,
    journal="dev.db",
    policy=cfg.policy,       # mapped requires_trusted rules
    budget=cfg.budget,       # mapped $, steps, seconds limits
    grants=cfg.grants,       # allow_tools list (when deny_unlisted is on)
)
print("gateway-only rules:", cfg.warnings)
```

`jl.gateway_config.load` reads the same native gateway TOML used in
production. Gateway-only features (shell classification, argument constraints,
receipts, egress allow-lists, context-label `no_flow`, daily/rate windows,
output labels) are surfaced in `cfg.warnings` rather than silently dropped; run
through the gateway/sandbox when those are the boundary you are testing.
`jl.Policy.load("jackline.toml")` and `jackline policy simulate --policy
jackline.toml` also accept gateway TOML directly.

```bash
export JACKLINE_TRACE_FILE=traces.jsonl
jackline ui --journal dev.db --traces traces.jsonl
```

Use the local side drawer (`/embed.js`, `<jackline-devtools-drawer>`) or the
DevTools UI to inspect the waterfall, Dialogue tab, annotations and span
details while you develop. To iterate from the browser, start
`jackline ui --agent myapp.agents:agent --model myapp.models:cheap` and use
the Playground card on a recorded run (live tools, hard budget). Then iterate
quickly:

- `jackline playground RUN --agent ...` — edit prompt/system/model from a recorded run.
- `jackline eval cases.json --judge-model ...` — replay cases, regression reports and LLM judging.
- `jackline policy simulate --policy jackline.toml` — test a policy change against history.
- `jackline annotate RUN --label good` / `jackline annotations --promote cases.json` — turn feedback into eval cases.
- `jl.postmortem.report(...)` / `jackline postmortem RUN` — check what would be in an incident report.

Local runs use the same refusal codes, approval checks, labels and budget logic
as the gateway. The same gateway config can be exercised with
`jackline-gateway verify` and `jackline-gateway describe`.

## 2. Production: enforce and observe in real time

Run the gateway with that same `jackline.toml` in `enforce` mode. The gateway
keeps provider keys server-side, enforces policy, budgets, tripwires, approvals
and egress allow-lists, and writes the shared format-1 journal plus its gateway
tables.

For live inspection, choose one or both trace sinks:

```toml
# Send OpenInference spans to a collector / Phoenix (protobuf default, JSON supported)
[otel]
endpoint = "https://phoenix.example.com"
project_name = "support-agent"

# Or, for local debugging, send JSON spans straight to the local DevTools server
# endpoint = "http://127.0.0.1:8011"
# format = "json"
```

```bash
jackline-gateway serve --config jackline.toml
jackline-gateway report --config jackline.toml --since 7d --scope agents/task:*
jackline ui --journal /var/lib/jackline/journal.db --traces gateway-traces.jsonl
```

Provider/admin/webhook secrets can come from the environment or mounted
`*_FILE` secret files populated by Vault Agent/Kubernetes/Docker secrets. The
gateway holds `OPENAI_API_KEY` server-side; the agent receives
only a scoped gateway key, which a broker can mint short-lived and bound to one
scope/run (`POST /jackline/v1/admin/keys/issue`, `jackline-gateway keys issue`)
and revoke when the task ends.

The local DevTools server accepts `POST /v1/traces` OTLP JSON when started with
`--traces`, so production gateway spans can appear in the same trace/dialogue
UI while the gateway keeps exporting to Phoenix. For out-of-band incident
notifications, configure `[alerts] webhook_url` with the event names above;
the gateway posts signed JSON metadata asynchronously on refusals, blocked
tools, denied approvals, tripwires and PQ egress refusals. Gateway journals are readable
by DevTools for run timelines, search, annotations and postmortem cards; the
live toggle refreshes while a task runs. Delegated capabilities propagate
labels and lineage through signed headers and a sub-budget ledger backed by
the journal in memory mode or by the shared Redis/PostgreSQL `[budget_store]`
across hosts.

## 3. Postmortem: reconstruct what happened

After an incident, use the recorded journal + trace + annotations without
executing anything:

```bash
jackline --journal runs.db postmortem RUN-ID \
  --traces traces.jsonl \
  --annotations runs.db.annotations.jsonl \
  --baseline good-run \
  --out incident.json
```

The report includes:

- outcome/error, spend and tokens, effect/LLM/tool counts;
- policy rules and budget limits from the recorded run;
- a timeline of calls, refusals, approvals and run end;
- trace summaries with error counts and span details when spans are available;
- human annotations, optional baseline diff and findings;
- suggested next steps (`annotate`, `snapshot`, promote eval case, simulate policy).

DevTools also exposes `GET /api/postmortem/RUN_ID` and shows the same summary
card above a journal run's entries. `jackline postmortem --json` or `--out`
produces machine-readable data for incident tickets or dashboards; the report
reads stored fields only, so gateway payload redaction/hashing rules still
apply to what can appear in it.

## From incident to regression and policy check

`jackline incident RUN` runs the review loop in one command without executing
the agent or calling a model:

```bash
jackline --journal runs.db incident RUN \
  --annotations runs.db.annotations.jsonl \
  --label good --note "fixed with prompt v2" --author alice --tag regression \
  --promote incidents/cases.json \
  --policy candidate-policy.json --since 30d \
  --out incidents/report.json
```

It always builds the postmortem report, optionally appends an annotation,
promotes **that run's** annotations into a versioned eval dataset
(`--promote`), and — when `--policy` is given — simulates the candidate library
policy over recorded runs and includes `runs_blocked`/`runs_need_human`. The
JSON report (`jackline-incident-loop/1`) has `postmortem`, `annotation`,
`dataset`, `policy_simulation` and suggested `next` commands; text mode prints
a compact summary. `jl.incident.run(...)` is the Python equivalent.

## The shared loop

```
local dev (playground/evals/annotations)
      │  same policy + budget model + journal + span schema
      ▼
production gateway (enforce + OTLP/journal + live DevTools)
      │  same journal entries, labels, refusals and span attributes
      ▼
postmortem (timeline + traces + annotations + baseline)
      │  annotate / snapshot / promote to eval / simulate policy
      └──────────────────────────────────────────────────────▶ back to local dev
```

That is the intended “one line” model: guardrails and budgets are enforced by
the same primitives everywhere, while traces and journals make performance and
incidents observable across the whole lifecycle.
