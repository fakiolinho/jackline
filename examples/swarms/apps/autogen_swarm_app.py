"""AutoGen AgentChat Swarm: triage hands off to the refunds agent."""

import asyncio
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "frameworks" / "apps"))
import scenario
from autogen_agentchat.agents import AssistantAgent
from autogen_agentchat.conditions import MaxMessageTermination
from autogen_agentchat.teams import Swarm
from autogen_ext.models.openai import OpenAIChatCompletionClient


async def main():
    api, stream, gw, key = scenario.args()
    model_info = {
        "vision": False,
        "function_calling": True,
        "json_output": False,
        "family": "unknown",
        "structured_output": False,
    }
    if api == "anthropic":
        from autogen_ext.models.anthropic import AnthropicChatCompletionClient

        client = AnthropicChatCompletionClient(
            model=scenario.ANTHROPIC_MODEL,
            base_url=gw,
            api_key=key,
            max_tokens=512,
            model_info=model_info,
        )
    else:
        client = OpenAIChatCompletionClient(
            model=scenario.OPENAI_MODEL,
            base_url=f"{gw}/v1",
            api_key=key,
            model_info=model_info,
        )
    triage = AssistantAgent(
        "triage",
        model_client=client,
        tools=[scenario.search_documents],
        handoffs=["refunds"],
        model_client_stream=stream,
        system_message="You triage retail requests. Search first, then hand off refunds.",
    )
    refunds = AssistantAgent(
        "refunds",
        model_client=client,
        tools=[scenario.refund_order],
        model_client_stream=stream,
        system_message="You handle refunds.",
    )
    team = Swarm(
        [triage, refunds],
        termination_condition=MaxMessageTermination(8),
        max_turns=8,
    )
    if stream:
        last = None
        async for message in team.run_stream(task=scenario.PROMPT):
            last = message
        scenario.done(getattr(last, "content", ""))
    else:
        result = await team.run(task=scenario.PROMPT)
        scenario.done(result.messages[-1].content)


asyncio.run(main())
