"""Agency Swarm: triage hands off to the refunds agent through a communication flow."""

import asyncio
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "frameworks" / "apps"))
import scenario
from agency_swarm import (
    Agency,
    Agent,
    OpenAIChatCompletionsModel,
    OpenAIResponsesModel,
    function_tool,
    set_tracing_disabled,
)
from agency_swarm.tools import Handoff
from openai import AsyncOpenAI

api, stream, gw, key = scenario.args()
set_tracing_disabled(True)
client = AsyncOpenAI(base_url=f"{gw}/v1", api_key=key)
if api == "openai-responses":
    model = OpenAIResponsesModel(model=scenario.OPENAI_MODEL, openai_client=client)
else:
    model = OpenAIChatCompletionsModel(model=scenario.OPENAI_MODEL, openai_client=client)

triage = Agent(
    name="triage",
    instructions="You triage retail requests. Search first, then hand off refunds.",
    model=model,
    tools=[function_tool(scenario.search_documents)],
)
refunds = Agent(
    name="refunds",
    instructions="You handle refunds.",
    model=model,
    tools=[function_tool(scenario.refund_order)],
)
agency = Agency(triage, communication_flows=[(triage, refunds, Handoff)])
if stream:

    async def run_stream():
        response = agency.get_response_stream(scenario.PROMPT)
        async for _ in response:
            pass
        result = await response.wait_final_result()
        return getattr(result, "final_output", None) or str(result)

    scenario.done(asyncio.run(run_stream()))
else:
    result = agency.get_response_sync(scenario.PROMPT)
    text = getattr(result, "final_output", None) or str(result)
    scenario.done(text)
