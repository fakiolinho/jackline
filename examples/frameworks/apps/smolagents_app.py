"""smolagents `ToolCallingAgent`, with its OpenAI-compatible model."""

import scenario
from smolagents import OpenAIServerModel, ToolCallingAgent, tool

api, stream, gw, key = scenario.args()


@tool
def search_documents(query: str) -> str:
    """Search the help center.

    Args:
        query: What to search for.
    """
    return scenario.search_documents(query)


@tool
def refund_order(order_id: str, amount: float, currency: str) -> str:
    """Refund an order.

    Args:
        order_id: The order.
        amount: How much to refund.
        currency: The currency.
    """
    return scenario.refund_order(order_id, amount, currency)


model = OpenAIServerModel(model_id=scenario.OPENAI_MODEL, api_base=f"{gw}/v1", api_key=key)
agent = ToolCallingAgent(tools=[search_documents, refund_order], model=model, max_steps=4, verbosity_level=0)
scenario.done(agent.run(scenario.PROMPT))
