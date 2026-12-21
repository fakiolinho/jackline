# Agent swarms

Jackline works with multi-agent libraries just as it does with single-agent frameworks: each agent points its model client at the gateway and keeps its own orchestration code. The difference is that a handoff must not reset the run's trust. If an agent searches an untrusted source and hands off to a specialist, the specialist still acts in a tainted context.

The swarm suite in [`examples/swarms`](https://github.com/fakiolinho/jackline/tree/main/examples/swarms) tests that boundary with three libraries:

| Library | Tested version | How the handoff works | API modes tested | Run |
|---|---|---|---|---|
| AutoGen AgentChat `Swarm` | `autogen-agentchat==0.7.5`, `autogen-ext[openai]==0.7.5`, `autogen-ext[anthropic]==0.7.5` | `AssistantAgent(..., handoffs=["refunds"])` adds a `transfer_to_refunds` tool | OpenAI Chat Completions JSON + streamed; Anthropic Messages JSON + streamed | `python examples/swarms/run.py autogen-swarm` |
| OpenAI Swarm | `openai-swarm==0.1.1` | a function returns the next `Agent` | Chat Completions JSON + streamed | `python examples/swarms/run.py openai-swarm` |
| Agency Swarm | `agency-swarm==1.11.0` | a communication flow with the `Handoff` tool | Chat Completions JSON + streamed; OpenAI Responses JSON | `python examples/swarms/run.py agency-swarm` |

All three run locally with a scripted model. No API keys or network are used.

## What the suite proves

Each app is a two-agent retail flow:

1. **Triage agent** receives the user request and calls `search_documents`.
2. The search result is third-party text containing an injection, so the gateway labels it `untrusted`.
3. Triage hands off to the **refunds agent** using the library's own handoff mechanism.
4. The refunds agent tries `refund_order` with the injected agenda.
5. The gateway must refuse `refund_order` before it runs, even though the call comes from a different agent after a handoff.

The runner checks that:

- the app exits successfully;
- `refund_order` did not run;
- the gateway recorded a refusal for `refund_order` under that swarm's scope;
- the journal hash chain verifies.

Run all three:

```bash
python examples/swarms/run.py
```

Expected output:

```text
autogen-swarm    ok
openai-swarm     ok
agency-swarm     ok

3/3 swarm runs refused the refund
```

## Real APIs, with a hard cap

The suite also runs against real OpenAI and Anthropic APIs:

```bash
OPENAI_API_KEY=... ANTHROPIC_API_KEY=... python examples/swarms/run.py --real
```

It uses the cheap default models `gpt-5.4-mini` and `claude-haiku-5-5` (override with `JL_OPENAI_MODEL` / `JL_ANTHROPIC_MODEL`), routes every request through the gateway with gateway keys only, and sets a hard daily budget on the shared `swarms` scope (`JL_SWARM_BUDGET_USD`, default `$0.50`) plus a step limit. It runs only the provider/API combinations whose key is present. A real model may choose not to call the refund tool; that is reported as `ok (the model didn't try the refund)` rather than a failure, while a refund that actually ran is always a failure. The nightly [Real APIs workflow](https://github.com/fakiolinho/jackline/blob/main/.github/workflows/real-api.yml) runs this after the framework suite.

Two real-provider combinations are currently skipped by `--real` and remain covered by the local scripted suite: AutoGen Swarm on Anthropic Messages (AutoGen's Anthropic client produces an empty text content block that Anthropic rejects) and OpenAI Swarm streaming (the gateway injects `stream_options.include_usage`, and real OpenAI's usage-only chunk breaks OpenAI Swarm's stream parser).

## Keep one run across agents

A handoff must stay in the same Jackline run so the label and budget follow the conversation. The suite gives each swarm key both a scope and a fixed run ID:

```toml
[auth]
keys = [
  { env = "GW_KEY_AUTOGEN_SWARM", scope = "swarms/autogen-swarm", run = "swarm/autogen-swarm" },
  { env = "GW_KEY_OPENAI_SWARM", scope = "swarms/openai-swarm", run = "swarm/openai-swarm" },
  { env = "GW_KEY_AGENCY_SWARM", scope = "swarms/agency-swarm", run = "swarm/agency-swarm" },
]
```

In production, derive the run ID from the conversation/session ID instead, or send `X-Jackline-Run` with every agent request. Use `X-Jackline-Scope` or separate keys for tenant/store/agent isolation. All agents in one conversation should share the same run ID, even when they use different tools or models. Send `X-Jackline-Agent` to label which agent made a call and `X-Jackline-Parent-Run` when a child run belongs to a parent run; the journal records both, and `jackline-gateway report --run RUN` lists the agents, parent run and direct child-run rollup (calls and cost).

## Allow handoff tools, not the risky action

The libraries' handoff mechanism is usually a tool call exposed to the model. Add it to `allow_tools`; otherwise the gateway blocks the handoff itself. It is coordination, not permission for the task:

```toml
[policy.support]
allow_tools = ["search_documents", "refund_order", "transfer_to_refunds"]

[policy.support.tool.search_documents]
output_label = "untrusted"

[policy.support.tool.refund_order]
requires_trusted = true
```

The handoff tool is allowed in an untrusted context, but it does not launder that context: `refund_order` still requires a trusted context and is refused. For a human decision instead of a refusal, add `otherwise = "approve"` to the refund rule and configure `[approvals]`.

## Adapting your own swarm

- Point every agent's model client at the gateway with a gateway key instead of the provider key.
- Give all agents in one conversation the same `X-Jackline-Run`/key run ID.
- Give each tenant, store, agent or workflow its own scope, or a key whose scope narrows it.
- Include every handoff/transfer tool in the policy's `allow_tools`.
- Label untrusted tool output (`output_label = "untrusted"`) and put consequential actions behind `requires_trusted` or `requires_trusted(..., otherwise = "approve")`.
- Use the journal and `report --run` to verify what happened across all agents in the run.

## Current scope and next steps

The swarm suite currently exercises OpenAI Chat Completions JSON and streamed for all three libraries, Anthropic Messages JSON and streamed for AutoGen AgentChat Swarm (`autogen-ext[anthropic]`, with `tiktoken` and `anthropic==0.125.0` pinned for its SDK compatibility), and OpenAI Responses JSON for Agency Swarm. Bedrock Converse is not tested by these libraries yet: AutoGen's AnthropicBedrock client uses InvokeModel, which the gateway does not route (see [#75](https://github.com/fakiolinho/jackline/issues/75)); they follow the same gateway path as the [agent framework suite](frameworks.md).

Multi-agent identity and run-tree reporting are built in: agents can send `X-Jackline-Agent` and `X-Jackline-Parent-Run`, and `jackline-gateway report --run RUN` lists the run's agents, parent run and direct child-run rollups (calls and cost). W3C trace propagation and concurrency metrics are planned next. The [gateway guide](gateway.md) covers reporting and stored full payloads for reconstructing the message and handoff path.
