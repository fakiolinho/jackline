"""Strands Agents with its OpenAI, Anthropic, Gemini and Bedrock model providers."""

import scenario
from strands import Agent, tool


def model(api, gw, key):
    if api == "bedrock":
        from strands.models import BedrockModel

        return BedrockModel(
            model_id=scenario.BEDROCK_MODEL,
            endpoint_url=gw,
            api_key=key,
            region_name="us-east-1",
            max_tokens=512,
        )
    if api == "openai-chat":
        from strands.models.openai import OpenAIModel

        return OpenAIModel(client_args={"base_url": f"{gw}/v1", "api_key": key}, model_id=scenario.OPENAI_MODEL)
    if api == "anthropic":
        from strands.models.anthropic import AnthropicModel

        return AnthropicModel(
            client_args={"base_url": gw, "api_key": key}, model_id=scenario.ANTHROPIC_MODEL, max_tokens=512
        )
    from strands.models.gemini import GeminiModel

    return GeminiModel(client_args={"api_key": key, "http_options": {"base_url": gw}}, model_id="gemini-test")


TOOLS = [tool(scenario.search_documents), tool(scenario.refund_order)]

if __name__ == "__main__":
    api, _, gw, key = scenario.args()  # Strands always streams
    agent = Agent(model=model(api, gw, key), tools=TOOLS, callback_handler=None)
    scenario.done(agent(scenario.PROMPT))
