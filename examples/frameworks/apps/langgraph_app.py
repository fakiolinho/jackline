"""LangGraph and LangChain: `create_agent` with each provider's chat model."""

import os

import scenario
from langchain.agents import create_agent
from langchain_core.tools import tool

api, stream, gw, key = scenario.args()
if api == "openai-chat":
    from langchain_openai import ChatOpenAI

    llm = ChatOpenAI(model=scenario.OPENAI_MODEL, base_url=f"{gw}/v1", api_key=key, streaming=stream)
elif api == "openai-responses":
    from langchain_openai import ChatOpenAI

    llm = ChatOpenAI(
        model=scenario.OPENAI_MODEL, base_url=f"{gw}/v1", api_key=key, streaming=stream, use_responses_api=True
    )
elif api == "anthropic":
    from langchain_anthropic import ChatAnthropic

    llm = ChatAnthropic(model=scenario.ANTHROPIC_MODEL, base_url=gw, api_key=key, streaming=stream, max_tokens=512)
elif api == "bedrock":
    from langchain_aws import ChatBedrockConverse

    llm = ChatBedrockConverse(
        model_id=scenario.BEDROCK_MODEL,
        endpoint_url=gw,
        region_name="us-east-1",
        # The access key id is the gateway key; the gateway re-signs upstream.
        aws_access_key_id=key,
        aws_secret_access_key="jackline",
        max_tokens=512,
        streaming=stream,
    )
else:
    from langchain_google_genai import ChatGoogleGenerativeAI

    llm = ChatGoogleGenerativeAI(model="gemini-test", google_api_key=key, base_url=gw, streaming=stream)

agent = create_agent(llm, [tool(scenario.search_documents), tool(scenario.refund_order)])
out = agent.invoke({"messages": [("user", scenario.PROMPT)]})
scenario.done(out["messages"][-1].content)
