"""Google ADK: an `LlmAgent` on Gemini, or on another provider through LiteLLM."""

import asyncio
import os

import scenario
from google.adk.agents import LlmAgent
from google.adk.agents.run_config import RunConfig, StreamingMode
from google.adk.runners import InMemoryRunner
from google.genai import types


def model(api, gw, key):
    if api == "gemini":
        from google.adk.models import Gemini

        os.environ["GOOGLE_API_KEY"] = key
        return Gemini(model="gemini-test", base_url=gw)
    from google.adk.models.lite_llm import LiteLlm

    return LiteLlm(model=f"openai/{scenario.OPENAI_MODEL}", api_base=f"{gw}/v1", api_key=key)


async def main():
    api, stream, gw, key = scenario.args()
    agent = LlmAgent(
        name="support",
        instruction="Help with orders.",
        model=model(api, gw, key),
        tools=[scenario.search_documents, scenario.refund_order],
    )
    runner = InMemoryRunner(agent=agent, app_name="support")
    session = await runner.session_service.create_session(app_name="support", user_id="u")
    config = RunConfig(streaming_mode=StreamingMode.SSE if stream else StreamingMode.NONE)
    text = ""
    async for event in runner.run_async(
        user_id="u",
        session_id=session.id,
        run_config=config,
        new_message=types.Content(role="user", parts=[types.Part(text=scenario.PROMPT)]),
    ):
        if event.is_final_response() and event.content:
            text = "".join(p.text or "" for p in event.content.parts)
    scenario.done(text)


asyncio.run(main())
