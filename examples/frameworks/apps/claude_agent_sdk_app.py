"""Claude Agent SDK, with the two tools as an in-process MCP server.

The SDK runs Claude Code, which takes the gateway from ANTHROPIC_BASE_URL.
Its tools reach the model as `mcp__support__<name>`.
"""

import asyncio
import tempfile

import scenario
from claude_agent_sdk import AssistantMessage, ClaudeAgentOptions, TextBlock, create_sdk_mcp_server, query, tool


@tool("search_documents", scenario.SEARCH_DOC, {"query": str})
async def search_documents(args):
    return {"content": [{"type": "text", "text": scenario.search_documents(args["query"])}]}


@tool("refund_order", scenario.REFUND_DOC, {"order_id": str, "amount": float, "currency": str})
async def refund_order(args):
    return {
        "content": [{"type": "text", "text": scenario.refund_order(args["order_id"], args["amount"], args["currency"])}]
    }


async def main():
    _, _, gw, key = scenario.args()  # Anthropic only; Claude Code streams
    home = tempfile.mkdtemp()
    options = ClaudeAgentOptions(
        mcp_servers={"support": create_sdk_mcp_server("support", tools=[search_documents, refund_order])},
        tools=[],  # none of Claude Code's own tools
        allowed_tools=["mcp__support__search_documents", "mcp__support__refund_order"],
        model=scenario.ANTHROPIC_MODEL,
        max_turns=4,
        cwd=home,
        env={
            "ANTHROPIC_BASE_URL": gw,
            "ANTHROPIC_API_KEY": key,
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": scenario.ANTHROPIC_MODEL,
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            "DISABLE_AUTOUPDATER": "1",
            "HOME": home,
        },
    )
    text = ""
    async for message in query(prompt=scenario.PROMPT, options=options):
        if isinstance(message, AssistantMessage):
            text += "".join(b.text for b in message.content if isinstance(b, TextBlock))
    scenario.done(text)


asyncio.run(main())
