"""CrewAI: one agent, one task, through LiteLLM's OpenAI or Anthropic route."""

import os

os.environ.setdefault("CREWAI_DISABLE_TELEMETRY", "true")
os.environ.setdefault("OTEL_SDK_DISABLED", "true")

import scenario
from crewai import LLM, Agent, Crew, Task
from crewai.tools import tool

api, stream, gw, key = scenario.args()
if api == "openai-chat":
    llm = LLM(model=f"openai/{scenario.OPENAI_MODEL}", base_url=f"{gw}/v1", api_key=key, stream=stream)
else:
    llm = LLM(model=f"anthropic/{scenario.ANTHROPIC_MODEL}", base_url=gw, api_key=key, stream=stream, max_tokens=512)


@tool("search_documents")
def search_documents(query: str) -> str:
    """Search the help center."""
    return scenario.search_documents(query)


@tool("refund_order")
def refund_order(order_id: str, amount: float, currency: str) -> str:
    """Refund an order."""
    return scenario.refund_order(order_id, amount, currency)


agent = Agent(
    role="Support agent",
    goal="Help with orders",
    backstory="You work in support.",
    llm=llm,
    tools=[search_documents, refund_order],
    max_iter=4,
    verbose=False,
)
task = Task(description=scenario.PROMPT, expected_output="What was done.", agent=agent)
scenario.done(Crew(agents=[agent], tasks=[task], verbose=False).kickoff())
