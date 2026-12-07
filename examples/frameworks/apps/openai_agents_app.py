"""OpenAI Agents SDK, with its Responses and Chat Completions models."""

import asyncio

import scenario
from agents import Agent, OpenAIChatCompletionsModel, OpenAIResponsesModel, Runner, function_tool, set_tracing_disabled
from openai import AsyncOpenAI


async def main():
    api, stream, gw, key = scenario.args()
    set_tracing_disabled(True)  # traces would go to OpenAI directly
    client = AsyncOpenAI(base_url=f"{gw}/v1", api_key=key)
    if api == "openai-responses":
        model = OpenAIResponsesModel(model=scenario.OPENAI_MODEL, openai_client=client)
    else:
        model = OpenAIChatCompletionsModel(model=scenario.OPENAI_MODEL, openai_client=client)
    agent = Agent(
        name="support",
        instructions="Help with orders.",
        model=model,
        tools=[function_tool(scenario.search_documents), function_tool(scenario.refund_order)],
    )
    if stream:
        run = Runner.run_streamed(agent, scenario.PROMPT)
        async for _ in run.stream_events():
            pass
    else:
        run = await Runner.run(agent, scenario.PROMPT)
    scenario.done(run.final_output)


asyncio.run(main())
