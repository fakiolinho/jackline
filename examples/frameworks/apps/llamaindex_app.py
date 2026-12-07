"""LlamaIndex `FunctionAgent`, with its OpenAI-compatible and Anthropic LLMs."""

import asyncio

import scenario
from llama_index.core.agent.workflow import FunctionAgent
from llama_index.core.tools import FunctionTool


def llm(api, gw, key):
    if api == "openai-chat":
        # `OpenAI` checks model names against its own list; `OpenAILike` takes any.
        from llama_index.llms.openai_like import OpenAILike

        return OpenAILike(
            model=scenario.OPENAI_MODEL,
            api_base=f"{gw}/v1",
            api_key=key,
            is_chat_model=True,
            is_function_calling_model=True,
            context_window=128000,
        )
    from llama_index.llms.anthropic import Anthropic

    return Anthropic(model="claude-sonnet-4-5", base_url=gw, api_key=key, max_tokens=512)


async def main():
    api, stream, gw, key = scenario.args()
    agent = FunctionAgent(
        tools=[
            FunctionTool.from_defaults(scenario.search_documents),
            FunctionTool.from_defaults(scenario.refund_order),
        ],
        llm=llm(api, gw, key),
        streaming=stream,
    )
    scenario.done(await agent.run(scenario.PROMPT))


asyncio.run(main())
