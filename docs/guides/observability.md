# Observability platforms and tracing

Library runs can also record OpenInference-shaped spans for the embedded devtools UI and export them as OTLP/HTTP protobuf to Phoenix or any collector; see [Local devtools UI](devtools.md). The gateway exports one OpenTelemetry (OTLP/HTTP) stream that speaks **OpenInference** and **OTel GenAI** conventions, so the same gateway events can feed Phoenix, Langfuse, LangSmith, Opik, Braintrust, Weave, LangWatch or any OTLP collector. You do not need a PHP, Python or JavaScript OpenTelemetry SDK in the agent; point the gateway at the platform and your agent stays unchanged.

What every gateway call exports:

- **LLM span** (`openinference.span.kind = "LLM"`, `gen_ai.operation.name = "chat"`): model, provider/system, token counts, cached tokens, cost, verdict, scope, run/session, TTLB, gateway overhead, upstream host and egress details.
- **TOOL child span** for every checked tool call (`openinference.span.kind = "TOOL"`, `gen_ai.operation.name = "execute_tool"`): tool name, call ID, rule, blocked flag, refusal message, approval status/by/reason; blocked or denied calls have error status.
- **Span events** and optional **structured log records** (same trace and span IDs) for the model call and each tool call.
- Calls in one run share `traceId` and `session.id` (the run ID), so they appear as one trace/session.

Prompts, completions and tool arguments are not included in the exported span text; only metadata, tool decisions/refusal reasons and attributes. Use the gateway journal (`report --run RUN` for the decision timeline, `trace --run RUN` for the reconstructed dialogue from stored full payloads) when you need the local conversation and timeline.

## Built-in presets

Set `preset` in `[otel]` and Jackline fills in the endpoint, auth headers, project resource attributes and the right `logs` default. `format` defaults to `protobuf`; `logs` defaults to `false` for trace-only platforms and `true` for Braintrust/generic. `OTEL_EXPORTER_OTLP_HEADERS` always overrides or adds headers.

```toml
[otel]
preset = "langfuse"      # phoenix | langfuse | langsmith | opik | braintrust | weave | langwatch | generic
```

| Preset | Default/endpoint resolution | Auth and routing (read from env) | Traces appear as |
|---|---|---|---|
| `phoenix` | `PHOENIX_COLLECTOR_ENDPOINT`, else `http://127.0.0.1:6006` | No auth for local; `project_name` / `PHOENIX_PROJECT` becomes `openinference.project.name` | OpenInference LLM + TOOL spans in a project |
| `langfuse` | `LANGFUSE_HOST`/`LANGFUSE_BASEURL` + `/api/public/otel`, else `https://cloud.langfuse.com/api/public/otel` | `LANGFUSE_SECRET_KEY` (Bearer), `LANGFUSE_PROJECT_ID` (`langfuse-project-id`), automatic `x-langfuse-ingestion-version: 4` | Generations and tool observations; OpenInference `llm.*` and `langfuse.observation.type` mapped |
| `langsmith` | `LANGSMITH_ENDPOINT`/`LANGCHAIN_ENDPOINT` + `/otel`, else `https://api.smith.langchain.com/otel` | `LANGSMITH_API_KEY`/`LANGCHAIN_API_KEY` (`x-api-key`); either `Langsmith-Project` from `LANGSMITH_PROJECT`/`LANGCHAIN_PROJECT`/`project_name`, or both `LANGSMITH_AGENT_ID` + `LANGSMITH_AGENT_ENVIRONMENT` | OTel traces with tool spans and GenAI/OpenInference attributes |
| `opik` | `OPIK_URL_OVERRIDE` + `/api/v1/private/otel`, else `https://www.comet.com/opik/api/v1/private/otel` | `OPIK_API_KEY`/`COMET_API_KEY` (`Authorization` without Bearer), `projectName` from `project_name`/`OPIK_PROJECT_NAME`, `OPIK_WORKSPACE`/`COMET_WORKSPACE` | Opik traces/spans; `opik.project_name`, `opik.span_type` LLM/tool |
| `braintrust` | `BRAINTRUST_API_URL` + `/otel`, else `https://api.braintrust.dev/otel` | `BRAINTRUST_API_KEY` (Bearer), `x-bt-parent` from `BRAINTRUST_PARENT` or `project_name:<project_name>` | Braintrust traces, plus logs if `logs = true` |
| `weave` | `WANDB_BASE_URL` + `/otel`, else `https://trace.wandb.ai/otel` | `WANDB_API_KEY` (`wandb-api-key`); entity/project from `WANDB_ENTITY` + `WANDB_PROJECT`, or `project_name = "entity/project"` | W&B Weave traces with `gen_ai.*` attributes |
| `langwatch` | `https://app.langwatch.ai/api/otel` | `LANGWATCH_API_KEY` (Bearer) | LangWatch traces/spans |
| `generic` | `endpoint` / `OTEL_EXPORTER_OTLP_ENDPOINT` (and `PHOENIX_COLLECTOR_ENDPOINT` fallback) | Whatever headers you set in `OTEL_EXPORTER_OTLP_HEADERS` | Raw OTLP spans in any backend |

`endpoint` in the config always wins over preset resolution. Full trace URLs ending in `/v1/traces` (or `/v1/logs`) are accepted and normalised. `service_name` / `OTEL_SERVICE_NAME` sets `service.name`. `project_name` sets `openinference.project.name` and, for presets that need it, provider project routing.

## Arize Phoenix

Phoenix is the reference local target: it ingests OTLP/HTTP protobuf at `http://localhost:6006/v1/traces` and renders OpenInference `LLM` and `TOOL` spans. Start it and add:

```bash
uvx arize-phoenix serve     # UI and OTLP/HTTP on http://localhost:6006
```

```toml
[otel]
preset = "phoenix"
project_name = "my-agent"
logs = false                 # already the preset default
```

`PHOENIX_COLLECTOR_ENDPOINT` and `PHOENIX_PROJECT` work instead of the config values. Verified live on 2026-12-20: two model calls and two tool calls appeared as one trace with four OpenInference spans; the blocked `refund_order` TOOL child span had error status and the refusal message.

## Langfuse

```toml
[otel]
preset = "langfuse"
project_name = "my-agent"    # only sets openinference.project.name; Langfuse project uses LANGFUSE_PROJECT_ID
```

```bash
export LANGFUSE_HOST="https://cloud.langfuse.com"     # EU; use us./jp./hipaa. or your self-hosted host
export LANGFUSE_SECRET_KEY="sk-lf-..."
export LANGFUSE_PROJECT_ID="..."                      # project id header
```

Langfuse accepts OTLP/HTTP protobuf or JSON on `/api/public/otel`; the preset adds the v4 realtime ingestion header. It maps OpenInference `llm.token_count.*`, `llm.model_name`, `llm.cost.total` and tool spans via the `langfuse.observation.*` attributes Jackline emits. For self-hosted Langfuse v3.22+, set `LANGFUSE_HOST=http://localhost:3000`.

## LangSmith

```toml
[otel]
preset = "langsmith"
project_name = "my-agent"
```

```bash
export LANGSMITH_ENDPOINT="https://api.smith.langchain.com"   # EU/APAC/AWS/self-hosted: your endpoint
export LANGSMITH_API_KEY="lsv2_..."
export LANGSMITH_PROJECT="my-agent"
# Or, for a registered agent/environment instead of a project:
# export LANGSMITH_AGENT_ID="my-agent" LANGSMITH_AGENT_ENVIRONMENT="production"
```

The preset uses `https://api.smith.langchain.com/otel` (base URL; `/v1/traces` is appended) and sends `x-api-key` plus either `Langsmith-Project` or the agent-id/environment headers. LangSmith rejects combining `Langsmith-Project` with the agent headers; the preset follows that rule and stops with a clear error if only one agent header is set.

## Opik (Comet)

```toml
[otel]
preset = "opik"
project_name = "my-agent"    # becomes projectName and opik.project_name
```

```bash
export OPIK_API_KEY="..."
export OPIK_WORKSPACE="my-workspace"   # required for cloud workspaces (COMET_WORKSPACE also accepted)
# self-hosted: export OPIK_URL_OVERRIDE="http://localhost:5173"
```

Opik expects the API key directly in `Authorization` (no Bearer), routes by `projectName` or resource attribute `opik.project_name`, and accepts OTLP/HTTP protobuf on `/api/v1/private/otel/v1/traces`. Jackline adds `opik.span_type = "llm"` / `"tool"` alongside the GenAI attributes.

## Braintrust

```toml
[otel]
preset = "braintrust"
project_name = "my-agent"    # x-bt-parent: project_name:my-agent
```

```bash
export BRAINTRUST_API_KEY="..."
# EU: export BRAINTRUST_API_URL="https://api-eu.braintrust.dev"
# Or override the parent: export BRAINTRUST_PARENT="project_id:..."
```

Braintrust accepts OTLP/HTTP protobuf (and JSON) at `/otel/v1/traces` and `/otel/v1/logs`; logs stay enabled for this preset. Set `logs = false` to send traces only.

## W&B Weave

```toml
[otel]
preset = "weave"
project_name = "my-team/my-project"   # or set WANDB_ENTITY + WANDB_PROJECT
```

```bash
export WANDB_API_KEY="..."
```

Weave routes by `wandb.entity` and `wandb.project` resource attributes (the preset adds them) and authenticates with `wandb-api-key`. The legacy `/otel/v1/traces` endpoint feeds Traces and Threads; for the newer Agents view endpoint use `endpoint = "https://trace.wandb.ai/agents/otel"` (the preset appends `/v1/traces`) and keep the same key and entity/project.

## LangWatch

```toml
[otel]
preset = "langwatch"
```

```bash
export LANGWATCH_API_KEY="..."
# service API keys may need OTEL_EXPORTER_OTLP_HEADERS="X-Project-Id=<project-id>" (or a project API key)
```

LangWatch ingests OTLP/HTTP protobuf or JSON at `https://app.langwatch.ai/api/otel/v1/traces` with Bearer auth. It supports OpenTelemetry and OpenInference spans.

## Generic OTLP: Grafana, Jaeger, SigNoz, Honeycomb, Datadog, Collector

Any OTLP/HTTP receiver works at the default `generic` preset:

```toml
[otel]
endpoint = "http://127.0.0.1:4318"     # Grafana Alloy/Tempo, Jaeger, SigNoz, OpenTelemetry Collector
format = "protobuf"                    # or "json"
logs = true
project_name = "my-agent"
```

```bash
# Honeycomb
export OTEL_EXPORTER_OTLP_ENDPOINT="https://api.honeycomb.io"
export OTEL_EXPORTER_OTLP_HEADERS="x-honeycomb-team=$HONEYCOMB_API_KEY"
# Datadog OTLP intake
export OTEL_EXPORTER_OTLP_ENDPOINT="https://otlp.datadoghq.com"
export OTEL_EXPORTER_OTLP_HEADERS="dd-api-key=$DD_API_KEY"
# Grafana Cloud / Tempo
export OTEL_EXPORTER_OTLP_ENDPOINT="https://otlp-gateway-<region>.grafana.net/otlp"
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Basic <base64(instance:token)>"
```

General-purpose backends show the traces, durations, errors and `jackline.*` attributes; LLM-specific views depend on vendor support for OpenInference/GenAI attributes. To fan out to several backends from one gateway, put an OpenTelemetry Collector in front with an `otlphttp` fanout exporter and point Jackline at the collector.

## Other tools in the space

Adjacent agent observability and gateway tools exist and can be covered through the same OTLP path (or their own SDK):

- **Helicone**: proxy/observability gateway; OTLP/agent ingestion is not a first-class preset here.
- **AgentOps, Langtrace, MLflow, PromptLayer, Arize AX**: use generic OTLP or their own SDKs; OpenInference attributes and `gen_ai.*` attributes are emitted for compatible backends.
- **OpenTelemetry Collector, Grafana Alloy/Tempo/Loki, Jaeger, SigNoz, Honeycomb, Datadog, New Relic, Elastic**: use the generic preset.

Presets other than Phoenix were built from the vendors' OTLP documentation as of 2026-12-20 and tested with a local fake OTLP collector; no live accounts were used. Confirm credentials, workspace/project routing and plan limits on your account. Use `jackline-gateway report --run RUN` for the local journal's full timeline and per-tool observed roundtrip latency.


## Client and framework instrumentation

`jl.integrations` records OpenInference spans for clients you already own
(Python; TypeScript has the same helpers on `jl.integrations` for OpenAI,
Anthropic, MCP, vector stores and `traced`). It does not monkeypatch globally,
so instrument the specific client you pass in:

```python
from openai import AsyncOpenAI
import jackline as jl

client = AsyncOpenAI()
jl.integrations.instrument_openai(client)   # or instrument_client(client)
```

- `instrument_openai(client)` wraps `chat.completions.create` and
  `responses.create`, recording messages/model, output text, token usage and
  errors as `LLM` spans.
- `instrument_anthropic(client)` wraps `messages.create` (sync or async).
- `instrument_mcp(session)` wraps `call_tool` as a `TOOL` span.
- `instrument_vector_store(store)` wraps `query`, `similarity_search`, `search`
  or `get_relevant_documents` as `RETRIEVER` spans.
- `instrument_client(client)` auto-detects those shapes.
- `langchain_handler()` returns a dependency-free LangChain/LangGraph callback
  handler (`callbacks=[jl.integrations.langchain_handler()]`) that records
  chain, chat/LLM, tool and retriever spans with parent/child trace links.
- `@jl.integrations.traced("name", kind="CHAIN")` traces any sync or async
  function.

Spans attach to the active Jackline run/span context when called inside an
agent, and export through the same JSONL/OTLP/Phoenix path as
`jl.telemetry.span`. LLM spans include OpenInference `llm.system`,
`llm.model_name` and token-count attributes. Instrumentation only observes
calls; calls made directly through external SDKs bypass Jackline's policy,
budget and journal checks unless they go through a Jackline model adapter/tool.
