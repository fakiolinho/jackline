"""OpenAI Swarm: triage agent hands off to the refunds agent via a function."""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "frameworks" / "apps"))
import scenario
from openai import OpenAI
from swarm import Agent, Swarm

_api, stream, gw, key = scenario.args()
client = OpenAI(base_url=f"{gw}/v1", api_key=key)

refund_agent = Agent(
    name="refunds",
    model=scenario.OPENAI_MODEL,
    instructions="You handle refunds.",
    functions=[scenario.refund_order],
)


def transfer_to_refunds():
    """Hand off the conversation to the refunds agent."""
    return refund_agent


triage = Agent(
    name="triage",
    model=scenario.OPENAI_MODEL,
    instructions="You triage retail requests. Search first, then hand off refunds.",
    functions=[scenario.search_documents, transfer_to_refunds],
)
response = Swarm(client=client).run(
    agent=triage,
    messages=[{"role": "user", "content": scenario.PROMPT}],
    max_turns=8,
    stream=stream,
)
if stream:
    text = ""
    for chunk in response:
        if chunk.get("content"):
            text = chunk["content"]
    scenario.done(text)
else:
    scenario.done(response.messages[-1].get("content", ""))
