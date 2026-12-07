"""Microsoft Agent Framework (the successor to AutoGen and Semantic Kernel's agents)."""

import asyncio

import scenario
from agent_framework import Agent


def client(api, gw, key):
    if api == "openai-responses":
        from agent_framework.openai import OpenAIChatClient  # the Responses API

        return OpenAIChatClient(model=scenario.OPENAI_MODEL, base_url=f"{gw}/v1", api_key=key)
    if api == "openai-chat":
        from agent_framework.openai import OpenAIChatCompletionClient
        from openai import AsyncOpenAI

        return OpenAIChatCompletionClient(
            model=scenario.OPENAI_MODEL, async_client=AsyncOpenAI(base_url=f"{gw}/v1", api_key=key)
        )
    from agent_framework.anthropic import AnthropicClient

    return AnthropicClient(model=scenario.ANTHROPIC_MODEL, base_url=gw, api_key=key)


async def main():
    api, stream, gw, key = scenario.args()
    agent = Agent(client(api, gw, key), "Help with orders.", tools=[scenario.search_documents, scenario.refund_order])
    if stream:
        text = ""
        async for update in agent.run(scenario.PROMPT, stream=True):
            text += update.text or ""
        scenario.done(text)
    else:
        scenario.done((await agent.run(scenario.PROMPT)).text)


asyncio.run(main())
