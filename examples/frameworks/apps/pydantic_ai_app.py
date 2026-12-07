"""PydanticAI, with its OpenAI (Chat and Responses), Anthropic and Google models."""

import asyncio

import scenario
from pydantic_ai import Agent


def model(api, gw, key):
    if api in ("openai-chat", "openai-responses"):
        from pydantic_ai.providers.openai import OpenAIProvider

        provider = OpenAIProvider(base_url=f"{gw}/v1", api_key=key)
        if api == "openai-chat":
            from pydantic_ai.models.openai import OpenAIChatModel

            return OpenAIChatModel(scenario.OPENAI_MODEL, provider=provider)
        from pydantic_ai.models.openai import OpenAIResponsesModel

        return OpenAIResponsesModel(scenario.OPENAI_MODEL, provider=provider)
    if api == "anthropic":
        from pydantic_ai.models.anthropic import AnthropicModel
        from pydantic_ai.providers.anthropic import AnthropicProvider

        return AnthropicModel(scenario.ANTHROPIC_MODEL, provider=AnthropicProvider(base_url=gw, api_key=key))
    from pydantic_ai.models.google import GoogleModel
    from pydantic_ai.providers.google import GoogleProvider

    return GoogleModel("gemini-test", provider=GoogleProvider(api_key=key, base_url=gw))


async def main():
    api, stream, gw, key = scenario.args()
    agent = Agent(model(api, gw, key), tools=[scenario.search_documents, scenario.refund_order])
    if stream:
        async with agent.run_stream(scenario.PROMPT) as run:
            scenario.done(await run.get_output())
    else:
        scenario.done((await agent.run(scenario.PROMPT)).output)


asyncio.run(main())
