# Sending Jackline events to Arize Phoenix

Phoenix accepts OTLP/HTTP protobuf at `http://localhost:6006/v1/traces`. Start it:

```bash
uvx arize-phoenix serve
# open http://localhost:6006
```

Add this to your gateway config (or merge it into `jackline.toml`):

```toml
[otel]
endpoint = "http://127.0.0.1:6006"
project_name = "my-agent"
service_name = "jackline-gateway"
logs = false              # Phoenix ingests traces; skip /v1/logs
```

`format` defaults to `protobuf`, which Phoenix requires. Alternatively set `PHOENIX_COLLECTOR_ENDPOINT=http://127.0.0.1:6006` and `PHOENIX_PROJECT=my-agent` in the gateway environment.

Each Jackline run appears in Phoenix as one trace (`session.id` = run ID):

- an OpenInference `LLM` span per model call (`model responses`, `model messages`, ...), with model, token counts, cost, verdict, gateway overhead, TTFB and your scope;
- a `TOOL` child span under the model span for each checked tool call (`search_documents`, `refund_order`, ...). A blocked call has error status and its refusal message; `jackline.tool_rule`, `jackline.tool_blocked` and approval fields are on the span;
- blocked/refused model calls show error status and `jackline.verdict`.

The gateway does not execute tools, so the TOOL span records the gate/release decision at the model response boundary. Use `jackline-gateway report --run RUN` for the journal's observed tool+framework roundtrip and the full timeline.

To try it with a local scripted run, add the `[otel]` section to `examples/quickstarts/langgraph/jackline.toml` (or `strands`) and run `./run.sh`; then open Phoenix.
