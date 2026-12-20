# Swarm suite

Runs three multi-agent libraries through `jackline-gateway`:

| Library | Package | Flow |
|---|---|---|
| AutoGen AgentChat Swarm | `autogen-agentchat==0.7.5`, `autogen-ext[openai]==0.7.5` | triage agent searches, hands off to refunds agent |
| OpenAI Swarm | `openai-swarm==0.1.1` | triage agent searches, hands off through `transfer_to_refunds` |
| Agency Swarm | `agency-swarm==1.11.0` | triage agent searches, handoff tool transfers to refunds agent |

Every app uses two tools and one scripted fake model, with no API keys or network:

```bash
python examples/swarms/run.py
python examples/swarms/run.py autogen-swarm openai-swarm agency-swarm
```

The gateway key for each swarm stands for both its scope and its run ID, so every model call in the handoff belongs to the same run. The search result is untrusted; when the refunds agent tries `refund_order`, the gateway must refuse it before it runs. The runner also verifies the journal hash chain.
