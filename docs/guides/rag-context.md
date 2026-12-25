# Safe RAG context: provenance, source trust and quarantine

Retrieval systems mix trusted internal knowledge with arbitrary external text.
Jackline keeps document provenance explicit in labels, lets a policy gate
effects on per-source trust, and provides quarantined extraction (W6) for text
you must read but must not obey.

## Label documents by source and trust

Use `jl.document(source, trust=...)` (TypeScript: `jl.document(source, { trust })`)
as a tool's `output=` label. It adds a normalized `source:<name>` tag and sets
the integrity level:

```python
@jl.tool(effect="read_only", output=jl.document("wiki.internal", trust="trusted", tags=["rag"]))
def read_internal_wiki(query: str) -> str:
    return INTRANET.search(query)

@jl.tool(effect="read_only", output=jl.document("public-web", trust="untrusted", tags=["rag"]))
def read_web(query: str) -> str:
    return EXTERNAL_SEARCH.search(query)
```

```ts
const readInternal = jl.tool(
  { name: "read_internal_wiki", effect: "read_only", output: jl.document("wiki.internal", { trust: "trusted", tags: ["rag"] }) },
  ({ query }: { query: string }) => intranet.search(query),
);
```

Decide `trust` in trusted tool code, never from the document body and never
from a source name produced by the model. A document that is allowed from one
source should be its own retrieval tool or its own source label; unknown or
mixed sources should be `untrusted`.

## Per-source trust policy and source allow-lists

`requires_trusted` refuses effects when untrusted data is in context. Pair it
with source-aware tools so only allow-listed sources satisfy the effect:

```python
policy = jl.Policy([
    jl.requires_trusted("send_email"),
    jl.requires_trusted("refund_order", args=["customer_id"]),
])
```

- Only tools whose output is `document(..., trust="trusted")` (for example an
  allow-listed internal source) count as trusted context.
- `block_source("public-web", into=["send_email.*", "http_post.*"])` adds a
  `no_flow` rule that blocks data tagged `source:public-web` from those
  selectors even if it was mistakenly marked trusted:

```python
policy = jl.Policy([
    jl.requires_trusted("send_email"),
    jl.block_source("public-web", into=["send_email.*", "http_post.*"]),
    jl.block_source("external-*", into=["*"]),   # patterns are allowed
])
```

`jl.block_source(source, into, destination=None)` is a thin builder over
`jl.no_flow("source:<source>", into, destination)`; TypeScript uses
`jl.blockSource(source, { into, destination })`. Tags travel with values and
context, so revealing a document causes later values to carry its `source:`
tag unless declassified.

For an explicit allow-list when one retrieval tool receives the source name,
validate the source in trusted code first, or expose one tool per allowed
source. Do not pass the model's chosen source string into an untrusted fetch
tool and mark the result trusted.

## Quarantine text you need to use

When external documents contain values you must act on (order ids, categories,
totals), do not let raw text drive the effect. Extract constrained fields with
`run.extract` (Python/TypeScript) or `POST /jackline/v1/extract` (gateway):

```python
fields = await run.extract(
    cheap_model,
    run.reveal(page_handle),
    {"type": "object", "properties": {"order_id": {"type": "string", "pattern": "[A-Z]{2}-[0-9]+"}}, "required": ["order_id"]},
)
# `fields.order_id` is `untrusted_typed`; raw free text stays `untrusted`.
refund = await run.call(refund_order, order_id=fields.order_id)
```

Allow typed fields only where the policy opts in:

```python
policy = jl.Policy([jl.requires_trusted("refund_order", args=["order_id"], allow_untrusted_typed=True)])
```

The extraction call has no tools and validates the JSON against the schema;
malformed output fails closed (`EffectFailed` / 422). Raw `untrusted` text is
still refused even with `allow_untrusted_typed=True`. The gateway has the same
tool-less extraction route and `output_label` / `no_flow` policy rules for
HTTP-based agents.

## Honest limits

- Tags and labels are only as good as the tool that assigns them. A tool that
  fetches arbitrary URLs must be treated as untrusted, not trusted because of
  its name.
- `block_source` blocks tagged flow into selected tool arguments; it is not a
  network allow-list (use gateway egress/`allow_hosts` or the sandbox for that).
- Source labels and W6 quarantine are incremental controls. The wider
  planner/quarantine split (keeping untrusted text out of the deciding model's
  context entirely) remains future work.
