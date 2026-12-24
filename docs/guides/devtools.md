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
any custom `CHAIN`/`RETRIEVER` spans you open. Set `capturePayloads: false` or
`JACKLINE_TRACE_PAYLOADS=0` to record span metadata without inputs/outputs.

## Start the local UI

```bash
jackline --journal runs.db ui --traces /tmp/jackline-traces.jsonl --port 8011
```

The server binds to `127.0.0.1` only. Open `http://127.0.0.1:8011/` to browse
traces, span trees, timings, prompt/tool inputs and outputs, and journal runs.

## Embed in your app

Use an iframe:

```html
<iframe src="http://127.0.0.1:8011/" style="width:100%;height:100%;border:0"></iframe>
```

Or load `http://127.0.0.1:8011/embed.js` and use the custom element:

```html
<script src="http://127.0.0.1:8011/embed.js"></script>
<jackline-devtools port="8011" style="height:600px"></jackline-devtools>
```

For a local side drawer, keep the panel read-only and pass the current scope or
PR context to your own wrapper; do not expose gateway or admin keys to browser
code.
