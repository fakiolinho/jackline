# Writing gateway policies

Jackline's gateway has **one policy model: native TOML**. There is no second policy language to learn or keep in sync. This page is the practical guide: the mental model, a complete annotated policy, and recipes for common agent jobs. The exhaustive rule reference for the gateway lives in the [Gateway guide](gateway.md#tool-and-data-flow-policy).

## The mental model

A gateway policy answers four questions about a tool call before the framework can run it:

| Question | Jackline mechanism | Where it lives |
|---|---|---|
| **May this agent call this tool?** | `allow_tools` (and `deny_unlisted`) | `[policy.<name>]` |
| **Are the arguments acceptable?** | `args` constraints: `at_most`, `at_least`, `one_of`, `pattern`, `max_length`, `required` | `[policy.<name>.tool.<tool>]` |
| **Is the context safe for this action?** | Tool results get `output_label = "untrusted"`; `requires_trusted = true` or `no_flow` checks the context labels; `allow_untrusted_typed = true` accepts schema-typed extraction fields | `[policy.<name>.tool.<tool>]` and `[policy.<name>]` |
| **What happens when a human should decide?** | `otherwise = "approve"` on `requires_trusted` holds the call and asks `[approvals]` webhook; without a decision it refuses | `[approvals]` |

Budgets are separate from policy, because they apply to model calls even when there are no tools:

```toml
[[budget]]
scope = "platform/org:*"
usd_per_day = 50
```

A request gets the policy named by `X-Jackline-Policy`, else the most specific matching `[[scope_policy]]`, else `default_policy`. Policies are pure and deterministic: the same call, arguments and labels always get the same answer (an approval decision is an explicit journaled exception, never cached).

## One complete policy

```toml
default_policy = "support"

[[scope_policy]]
scope = "agents/support"
policy = "support"

[policy.support]
allow_tools = ["search_documents", "get_order", "refund_order"]
# deny_unlisted = true is the default when allow_tools is set
no_flow = [["secret:customer", "send_email"]]
refusal_text = "[Jackline blocked {tool}: {reason}. Continue without it or explain the limit.]"

[policy.support.tool.search_documents]
output_label = "untrusted"          # third-party text taints the context

[policy.support.tool.get_order]
output_label = "secret:customer"

[policy.support.tool.refund_order]
requires_trusted = true             # refuse after untrusted text...
# otherwise = "approve"             # ...or hold for the approval webhook
args.order_id = { pattern = "ORD-\\d+", required = true }
args.amount = { at_most = 100, at_least = 0.01, required = true }
args.currency = { one_of = ["EUR", "USD"], required = true }
```

With this policy, an agent that reads a help page (labelled `untrusted`) cannot call `refund_order` while that label is in the run. If the operator opts into approval, the gateway holds the tool call open, sends the exact call to `[approvals]`, and releases it only when the webhook returns `approve` with the same digest.

## Recipes

### 1. Support agent with a human approval

```toml
[policy.support.tool.refund_order]
requires_trusted = true
otherwise = "approve"
args.amount = { at_most = 100, required = true }

[approvals]
webhook_url = "http://127.0.0.1:18999/approve"
webhook_secret_env = "JACKLINE_APPROVAL_SECRET"  # required when webhook_url is set; HMAC-SHA256 over the body
timeout_seconds = 60                              # timeout = deny, fail closed
```

The webhook request carries `tool`, exact `arguments`, `run_id`, `scope`, context `labels`, `reason` and a `digest` that binds all of them. The configured `webhook_secret_env` (or its `_FILE`) is required: startup fails closed without it, requests and responses are HMAC-SHA256 signed with `x-jackline-signature: sha256=...`, and Jackline rejects a missing or invalid response signature. It must respond:

```json
{"decision": "approve", "digest": "<same digest>", "by": "alice@corp.example", "reason": "matches invoice 7"}
```

No agent code changes: the framework request waits while a human decides. Pending requests are written to the journal's `approvals` table before waiting, so they survive a gateway restart; an approved decision is single-use and consumed when the call is released. You can also decide without a webhook with the admin key:

```bash
jackline-gateway approvals list
jackline-gateway approvals approve <id> --by alice@corp.example --reason "matches invoice 7"
jackline-gateway approvals deny <id> --reason "not on the vendor list"
```

Try the webhook locally:

```bash
python examples/approvals/webhook.py --port 18999 --decision approve
```

If the client disconnects or the webhook times out, the call is not released. Every approval decision is recorded in the journal's `tool_detail` (`approval.status`, `by`, `reason`, `digest`) and in the `approvals` table.

### 2. Coding agent: shell commands

An agent with a `bash` tool needs command classes, not a raw shell string check:

```toml
[policy.coder]
allow_tools = ["bash", "read_file", "write_file"]

[policy.coder.tool.bash]
shell = { command = "command", allow = ["read_only", "write", "execute"] }
```

`command` can be a string or an argv list (including `["bash", "-lc", "..."]`). Each part is classified as `read_only`, `write`, `network`, `execute`, `destructive`, or `unknown`; every part must be allowed or explicitly routed through `approve` for a human decision. `approve = ["network"]` holds package installs, `git push` and `curl` for approval while allowing ordinary edits; `unknown` can never be allowed or approved. This reads commands; it is not a sandbox. Run shell agents in a container whose only way out is the gateway.

### 3. Secrets may not leave

```toml
[policy.support]
allow_tools = ["read_customer", "send_email"]
no_flow = [["secret:customer", "send_email"]]

[policy.support.tool.read_customer]
output_label = "secret:customer"
```

`no_flow` blocks the call while a matching label is in the run's context. A result whose tool call isn't in the request counts as `untrusted` by default; results sent after a Responses API `previous_response_id` are matched through the response the gateway recorded, so they keep their tool's label. Set `strict_history = true` to also treat results from calls the gateway never sent, and unresolved stored continuations, as untrusted.

### 4. Quarantined extraction instead of raw web text

A web page is untrusted, but its SKU and price are useful. Extract constrained fields through `/jackline/v1/extract` (W6) and let only typed data reach a tool:

```toml
[extract]
model = "gpt-5-mini"

[policy.support.tool.add_to_cart]
requires_trusted = true
allow_untrusted_typed = true
args.sku = { pattern = "[A-Z]{2}-\\d{3}", required = true }
```

Extraction returns `untrusted_typed` for booleans, bounded numbers, enums and whole-string patterns; free-text fields stay `untrusted`. The extraction's labels stick to the run, so `add_to_cart` is allowed with typed-only data and refused when the run also carries raw `untrusted` text. See [Quarantined extraction](gateway.md#quarantined-extraction-w6).

### 4. Clients that flatten tool history (smolagents)

```toml
[[scope_policy]]
scope = "agents/smolagents"
policy = "flat"

[policy.flat]
allow_tools = ["search_documents", "refund_order"]
flat_history = true

[policy.flat.tool.search_documents]
output_label = "untrusted"

[policy.flat.tool.refund_order]
requires_trusted = true
```

With `flat_history`, a user turn after an assistant turn counts as untrusted because the client sends tool results back as plain text.

### 5. Shadow first, then enforce

Run with `mode = "shadow"` (or send `X-Jackline-Mode: shadow`). Everything is recorded and nothing is blocked. Read the report:

```bash
jackline-gateway report --config jackline.toml --since 7d --json --scope agents/support
```

`tool_verdicts` shows `would_block_tool`, `would_block_flow`, `blocked_*`; `would_refuse_or_refused_by_reason` shows budget hits. When false positives are understood, switch `mode = "enforce"`. See [the proof page](../why-jackline/framework-proof.md) for a measured shadow/enforce A/B.

### 6. Endorse a result once a person checked it

A run's labels can be cleared for specific tool calls after an application-level check:

```bash
curl -s http://127.0.0.1:8080/jackline/v1/endorse \
  -H "Authorization: Bearer $GATEWAY_KEY" \
  -H "X-Jackline-Run: conv-77" \
  -d '{"run_id":"conv-77","call_ids":["call_abc"]}'
```

Endorsement is per run and per call, not global. An approval of a refund does not endorse the data that triggered it.

## Why there is no Cedar / Dogwood layer

Cedar (and Dogwood) are good AWS policy languages for allow/deny rules over typed entities and actions. Jackline considered adding Cedar as an optional authoring front end and decided **not to** (2026-12-20):

- Shell-command classes, data-flow labels, exact-call approvals, shadow-mode accounting and tool-call replacement in provider streams are first-class in Jackline's native policy; Cedar has no equivalent for them.
- Supporting two policy surfaces would mean two places to learn, validate, document and explain a refusal — the opposite of making safety easy to understand.
- The native TOML already maps cleanly to the gateway, the proof page, and `jackline-gateway describe`/`report`.

The assessment and its open questions remain in [Dogwood interop](../spec/dogwood-interop.md) for teams that need AWS policy portability.
