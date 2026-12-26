# Local devtools UI and tracing

Jackline can record OpenInference-shaped spans for agent runs and serve a local
trace explorer you can open beside your app or embed in a side drawer.

## Enable library spans

Python:

```python
import jackline as jl

jl.telemetry.configure("/tmp/jackline-traces.jsonl")
# or set JACKLINE_TRACE_FILE=/tmp/jackline-traces.jsonl

@jl.tool(effect="read_only")
def search(query: str):
    return {"results": [...]}

async def agent(run: jl.Run):
    with jl.telemetry.span("retrieve", kind="RETRIEVER", input={"q": "beds"}) as span:
        docs = search("beds")
        span.output = docs
    return run.reveal(await run.call(search, query="beds"))
```

TypeScript:

```ts
import * as jl from "jackline";

jl.telemetry.configure("/tmp/jackline-traces.jsonl");

await jl.start(async (run, query: string) => {
  await jl.telemetry.span("retrieve", { kind: "RETRIEVER", input: { q: query } }, async (span) => {
    span.output = { results: [] };
  });
  return run.reveal(await run.call(search, { query }));
}, ["beds"], { journal: jl.journal.memory() });
```

Each run records an `AGENT` root span and nested `LLM` and `TOOL` spans, plus
any custom `CHAIN`/`RETRIEVER` spans you open. Payloads carry
`input.value`/`output.value`/mime-type attributes; LLM spans carry
`llm.system`, `llm.model_name` and `llm.token_count.*` metadata. Explicit
`configure()` captures payloads by default; environment-triggered tracing
(`JACKLINE_TRACE_FILE` or OTLP env vars alone) records metadata only unless
`JACKLINE_TRACE_PAYLOADS=1` is set explicitly. `capturePayloads: false` or
`JACKLINE_TRACE_PAYLOADS=0` also omits inputs/outputs. Trace files are created
owner-only (`0600`) because they can contain prompts and tool payloads.

**Export to Phoenix/OTLP.** Pass `otlp_endpoint` / `otlpEndpoint` (or set
`JACKLINE_TRACE_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` or
`OTEL_EXPORTER_OTLP_ENDPOINT`) to also send each span as OTLP/HTTP protobuf;
a collector base URL gets `/v1/traces` appended. `otlp_headers` or
`OTEL_EXPORTER_OTLP_HEADERS` adds auth/project headers:

```python
jl.telemetry.configure(otlp_endpoint="http://127.0.0.1:6006", otlp_headers={"x-project-name": "my-agent"})
```

JSONL and OTLP export can be used together; export failures are swallowed and
never break the agent. `jl.telemetry.flush()` waits for queued exports.

## Start the local UI

```bash
jackline --journal runs.db ui --traces /tmp/jackline-traces.jsonl --project epipla24
jackline ui --status
jackline ui --stop --project epipla24
```

The server binds to `127.0.0.1` only. Open the printed URL to browse traces,
span trees, timings, prompt/tool inputs and outputs, and journal runs.

**Ports for parallel projects.** Jackline keeps a small loopback server
registry in `~/.jackline/devtools.json` (override with
`JACKLINE_DEVTOOLS_REGISTRY`). `jackline ui` reuses the running server for the
same project/journal/traces instead of opening another port, remembers each
project's port in `last_ports`, and automatically takes the next free port in
`8011-8100` when several projects run side by side. Stale entries from dead
processes are pruned. Use `--project NAME` to label a workspace, `jackline ui
--status` to see active ports, and `jackline ui --stop` (optionally with
`--project` or `--port`) to stop a server and release its port. Ports are never
held while idle: the server unregisters on exit and `--stop` sends SIGTERM.

## One-command local stack: `jackline dev`

Instead of starting the gateway and DevTools separately, run both from the
project's `jackline.toml`:

```bash
jackline dev --config jackline.toml
# optional: --gateway-bin PATH, --ui-port 8011, --project myapp,
#           --traces FILE, --dataset FILE, --eval-report FILE,
#           --annotations FILE, --gateway-url URL, --admin-key-env ENV,
#           --no-ui
```

`jackline dev` reads `journal`, `listen` and `admin.key_env` from the config,
starts (or reuses) the gateway and a loopback DevTools server pointed at the
same journal, and prints the gateway URL, journal path and copy-paste embed
snippet for the in-app drawer. If a gateway is already healthy at the listen
address it is reused rather than started twice; DevTools reuses its registered
server/port for the same project too. When `[otel]` is not yet in the config,
`jackline dev` writes a temporary same-directory config copy with the local
`[otel] endpoint / format = "json"` section so gateway spans appear in DevTools
automatically (cleaned up on exit); if the config already has `[otel]` it is
used unchanged, and if a temporary file can't be written it prints the snippet
to add. `--no-ui` runs only the gateway; Ctrl-C stops processes/UI it started
(an already-running gateway is left alone).

## Scaffold a project with `jackline init`

Create a working local starter in any directory:

```bash
jackline init my-agent --framework langgraph
# or: --framework strands|openai-agents|pydantic-ai|crewai|llamaindex|
#     vercel-ai|mastra|langgraph-js|openai-agents-js|laravel|
#     claude-agent-sdk|google-adk|microsoft-agent-framework|smolagents|generic
```

It writes:

- `jackline.toml` with a gateway key env/scope (`agents/<directory>`), a
  starter tool policy (`search_documents` untrusted, `refund_order` requires a
  trusted context), budgets/prices and approval comments;
- `.env.example` (`OPENAI_API_KEY`, `GATEWAY_KEY`, `JACKLINE_ADMIN_KEY`);
- `devtools.html` with the `<jackline-devtools-drawer>` embed snippet.

It prints the framework-specific client snippet and next commands (`cp
.env.example .env`, fill the provider key, `jackline dev --config
jackline.toml`). Existing scaffold files are refused unless `--force` is
passed; custom scopes use `--scope agents/team/app`. Use `--json` for a
machine-readable summary (`directory`, `files`, `scope`, `framework`,
`snippet`, `next`).


## Embed in your app

Use an iframe:

```html
<iframe src="http://127.0.0.1:8011/" style="width:100%;height:100%;border:0"></iframe>
```

Or load `http://127.0.0.1:8011/embed.js` and use a custom element:

```html
<script src="http://127.0.0.1:8011/embed.js"></script>

<!-- Available DOM element (no drawer chrome, an existing container or iframe slot) -->
<jackline-devtools port="8011" style="height:600px"></jackline-devtools>

<!-- Floating DevTools side drawer/dialog with a toggle button, shadow-DOM isolated -->
<jackline-devtools-drawer port="8011" side="right" width="520px" label="Jackline"></jackline-devtools-drawer>
```

The drawer attaches a floating **Jackline** button and opens a non-modal side
dialog (`role="dialog"`, Escape closes, focus-visible styles, `jackline-open` /
`jackline-close` events). It creates the DevTools iframe only when open so a
closed drawer keeps no page loaded. Attributes: `port`, `src`, `side`
(`right`/`left`), `width`, `title`, `label`, and boolean `open`. Methods:
`.open()`, `.close()`, `.toggle()`. A global helper is also available:

```js
const drawer = JacklineDevtools.mount({ port: 8011, side: "right", open: true });
JacklineDevtools.open(drawer);
JacklineDevtools.close(drawer);
```

React works with the same script: React 19 can render
`<jackline-devtools-drawer port="8011" />` directly; for React 18 or control
via refs, render the tag with `ref` and call `ref.current.open()`/`.close()` in
an effect, or call `JacklineDevtools.mount(...)` inside a `useEffect` and
`remove()` it in cleanup. The component is dependency-free and the drawer
styles live in shadow DOM, so host app CSS does not leak in.

## Approvals queue

Start the local UI with a gateway URL and the name of an environment variable (or `*_FILE`) holding an admin key. The DevTools server proxies the approvals API server-side, so the browser never receives the admin key:

```bash
export JACKLINE_ADMIN_KEY=admin-secret
jackline --journal gateway.db ui \
  --gateway-url http://127.0.0.1:8080 --admin-key-env JACKLINE_ADMIN_KEY
```

The **Approvals** tab lists pending requests with tool, run/scope, reason, labels, arguments, quorum progress/votes and expiry, plus recent decisions. Approve/Deny buttons call the same-origin DevTools proxy (`POST /api/approvals/{id}/approve|deny`), which forwards to the gateway admin API with the server-side key; cross-origin writes are rejected. `GET /api/approvals` and `GET /api/approvals/{id}` proxy the list (filters `status`, `tool`, `scope`, `run`, `limit`) and detail endpoints. `/api/health` advertises `approvals: true`. Without `--gateway-url` the tab shows a disabled hint and the proxy returns 503 for writes.

The DevTools server only accepts loopback `Host` headers (`127.0.0.1`, `localhost` or `::1` on its bound port), so a DNS-rebinding page can't reach it through its own hostname. `--gateway-url` must be `https://` for non-loopback hosts (plain `http://` is allowed only for loopback) and the approvals proxy never follows redirects, so the admin key isn't forwarded to another origin.

## Annotations

The devtools UI and API include local human feedback for runs and spans,
separate from safety approvals and endorsements:

Trace summaries include **annotation labels** and **eval pass/fail counts** from `--annotations`/`--eval-report`, shown as badges in the sidebar and trace header. `GET /api/traces` accepts server-side filters: `status=ok|error`, `kind=LLM|TOOL|...`, `tool=NAME`, `run_id=...`, `annotation=LABEL`, `annotated=1|0`, `eval=pass|fail` and `q=TERM` (matches trace/span names, run/trace ids, tools, models and errors). The header trace filter switches between all/error/annotated/eval-failed/eval-passed views.

The **Traces** view also has **Add run to dataset** when `--dataset` files are configured: it appends the shown run to that configured dataset with optional `expect` JSON, bumps the dataset content-hash version (preserving its name/metadata) and rejects duplicates, unknown paths or unknown runs. `POST /api/datasets/promote` exposes the same operation and enforces the same-origin and configured-path checks; use it to turn a failed production trace into a regression case without leaving DevTools.

```bash
jackline --journal runs.db annotate good-run --label good --note "answered correctly"
jackline --journal runs.db annotate good-run --span SPAN_ID --trace TRACE_ID --label bad --note "wrong tool"
jackline --journal runs.db annotations --run good-run
```

Annotations are stored as JSONL next to the journal
(`<journal>.annotations.jsonl`, override with `--annotations FILE`). In the UI,
select a span or open a journal run and add a label/note in its Annotations
card. The API exposes `GET /api/annotations` (filter by `run_id`, `span_id`,
`trace_id`, `label`, `author`, `tag`) and `POST /api/annotations` with
`{"target":"run"|"span","target_id":"...","label":"...","note":"...","tags":[...]}`.
Annotations can be filtered and promoted to eval datasets with
`jackline annotations --promote cases.json`.

For a local side drawer, keep the panel read-only except for explicit
annotations/replay actions and do not expose gateway or admin keys to browser
code.


## Eval reports in DevTools

Serve one or more JSON reports produced by `jackline eval --out REPORT.json`
(individual files or a directory of `*.json` reports):

```bash
jackline ui --eval-report reports/ --eval-report latest.json
```

A new **Evals** tab shows each report's pass/fail counts, per-case checks and
baseline comparison regressions/fixed cases. Reports are read from disk on each
request so rerunning an eval appears on refresh. The local API exposes
`GET /api/evals` and returns summaries plus each report's cases. Reports are
served read-only over loopback; no eval command is executed by the UI.

Annotations list endpoints also accept `author` and `tag` query filters, and
the annotation form supports comma-separated tags.


## Online eval results in DevTools

Serve online guardrail JSONL files produced by `jackline online-evals --out
online.jsonl` (individual files or directories of `*.jsonl`):

```bash
jackline ui --journal runs.db --online-eval online.jsonl
```

The **Online evals** tab reads `/api/online-evals` and summarizes each
rule set/rule with pass count, failure count, pass rate and latest run, plus
recent per-run results and failed check details. Files are reread on each
request/refresh, so new results appear live; the panel is read-only and the
local API exposes `GET /api/online-evals` and `online_evals` in
`/api/health`.

## Trace debugging depth

- **Search** — the header search box filters traces (name, run id, trace id,
  kinds), journal runs (run id/status) and eval reports.
- **Live polling** — tick **Live** to refresh the current tab every 2 seconds.
- **Conversation reconstruction** — selecting an LLM span shows the recorded
  messages as a role/content conversation above the span detail panels.
- **Dialogue tab** — reconstructs the whole selected trace as a chat/timeline:
  LLM messages as role bubbles plus recorded assistant output, with TOOL and
  RETRIEVER spans as tool/retrieval cards in timestamp order. Multiple LLM
  calls show their own messages so agent loops and tool turns stay readable.
- **Before / after comparison** — the **Compare** tab calls
  `GET /api/diff?left=TRACE_ID&right=TRACE_ID` and aligns spans by kind, name
  and occurrence. Spans are reported as `same`, `changed`, `added` or
  `removed`; semantic changes compare status, error, input, output and
  model/tool attributes while ignoring run ids/session ids and duplicated
  payload attributes. Changed rows show before/after payloads side by side,
  making prompt-playground or policy changes easy to inspect.

The diff endpoint is read-only and loopback-only like the rest of the devtools
API.


## Gateway OTLP JSON ingestion

The local DevTools server accepts OTLP/HTTP JSON spans on `POST /v1/traces`
(also `/api/otlp/traces`) and appends them to the configured trace file so
gateway or SDK traces appear in the same local UI without a Phoenix collector.
Only JSON is accepted; protobuf requests return `415` with a hint to set the
exporter format. Cross-origin writes are rejected and request bodies are
capped at 16 MB.

Point a gateway at the local UI with JSON export:

```toml
[otel]
endpoint = "http://127.0.0.1:8011"
format = "json"
logs = false
```

```bash
jackline ui --traces gateway-traces.jsonl
```

The converter extracts OpenInference span kinds, `tool.name`, `llm.*`,
`jackline.*`, `session.id` and parsed `input.value`/`output.value`, maps OTLP
status codes to `ERROR`/`OK`, and keeps the original attributes (plus
`service.name`) for span detail. `POST /v1/logs` is accepted and ignored, so a
collector-style exporter can send both without errors. Python/TS OTLP exports
use protobuf by default and should keep going to Phoenix/collectors; their
local JSONL tracing already feeds DevTools.


## Prompt playground panel

Start the local UI with an agent (and optionally a model override) to enable a
**Playground** card on each journal run:

```bash
jackline ui --journal runs.db --traces traces.jsonl \
  --agent myapp.agents:support \
  --model myapp.models:cheap \
  --playground-budget-usd 0.25
```

The card edits the first user/system prompt for that recorded run and calls
`POST /api/playground`, which re-runs `jl.playground` from the recorded input
args with the original policy/grants and a hard budget (default $0.25 / 2 min).
The new run is appended to the same journal and the panel shows before/after
status/output/spend.

**Safety:** this executes the agent **live** — tool calls can have real side
effects and a real model costs money. Only enable `--agent` on a loopback dev
server with a trusted local agent, use a cheap/model override, and keep the
hard budget cap. Cross-origin POSTs are rejected. Without `--agent`,
`/api/health` reports `playground: false` and the endpoint returns 503.


## Annotation workflow status and assignment

Annotations stay append-only, but each record now has a workflow state
(`open`, `in_progress`, `resolved`) and optional `assignee`. Updates append an
`annotation_update` record; reads materialize the latest state.

```bash
jackline --journal runs.db annotate RUN --label bad --assignee alice
jackline --journal runs.db annotations --update ann-... --status resolved --assignee bob --actor carol
jackline --journal runs.db annotations --status open --assignee alice
```

DevTools annotation cards show the status/assignee and let you update them via
`POST /api/annotations/{id}` (`{"status":"resolved","assignee":"bob"}`),
`POST /api/annotations/{id}/comment` (`{"text":"needs a refund total","author":"sme"}`),
`POST /api/annotations/{id}/adjudicate` (`{"label":"good","note":"resolved","author":"lead"}`)
and `GET /api/annotations` accepts `status` and `assignee` filters;
`GET /api/annotations/agreement` returns pairwise agreement and Cohen's kappa.
CLI `--bulk-update ID...` moves several annotations together, `--comment ID --text`
appends comments and `--adjudicate ID --label ...` records reviewer decisions;
materialized annotations include their `comments` and adjudication fields. The
annotation panel in the UI shows comments/adjudication pills plus inter-annotator
agreement, and has **Comment** / **Adjudicate** controls backed by those APIs.

## Datasets and live eval runs

Load eval datasets into DevTools with `--dataset FILE|DIR` (repeatable). The
**Datasets** tab lists each dataset's cases and expects, and **Run eval**
executes `jl.evals.run_eval` over the configured journal without an agent or
judge (`POST /api/datasets/run` accepts only configured dataset paths).

```bash
jackline ui --journal runs.db --dataset tests/eval/cases.json --dataset tests/eval/smoke/
```

This is useful for checking recorded/replayed cases after new runs land; run
with `jackline eval ... --baseline` for regression comparisons and custom
judges.
