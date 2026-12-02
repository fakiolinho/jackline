"""MCP servers as Jackline tools (spec G3).

Each MCP tool becomes a Jackline tool whose manifest (name, description,
input schema) is pinned when granted. If the server later changes it, calls
are refused with ``ManifestChanged`` until the tool is granted again. Output
is untrusted by default, like any tool.

Works with a ``ClientSession`` from the official ``mcp`` Python SDK, or any
object with the same ``list_tools()`` and ``call_tool()`` methods.
"""

from __future__ import annotations

from typing import Any

from ._run import EffectClass, Tool
from .policy import LabelSpec

__all__ = ["Server", "connect"]


def _manifest(t: Any) -> dict[str, Any]:
    schema = getattr(t, "inputSchema", None) or getattr(t, "input_schema", None) or {}
    return {"name": t.name, "description": getattr(t, "description", "") or "", "input_schema": schema}


class Server:
    """A connected MCP server. Use ``server.tool(name)`` to get a Jackline tool."""

    def __init__(self, session: Any, name: str):
        self.session = session
        self.name = name
        self._manifests: dict[str, dict[str, Any]] = {}

    async def refresh(self) -> None:
        """Re-read the server's tool list (for example after a
        ``notifications/tools/list_changed`` message)."""
        listed = await self.session.list_tools()
        tools = getattr(listed, "tools", listed)
        self._manifests = {t.name: _manifest(t) for t in tools}

    def tool(self, name: str, *, effect: EffectClass = "irreversible", output: LabelSpec | None = None) -> Tool:
        """A Jackline tool that calls ``name`` on this server."""
        if name not in self._manifests:
            raise KeyError(f"MCP server `{self.name}` has no tool `{name}`")

        async def call(**arguments: Any) -> Any:
            result = await self.session.call_tool(name, arguments=arguments)
            content = getattr(result, "content", result) or []
            texts = [getattr(c, "text", None) for c in content]
            text = "\n".join(t for t in texts if t is not None)
            if getattr(result, "isError", False):
                raise RuntimeError(text or f"MCP tool `{name}` failed")
            structured = getattr(result, "structuredContent", None)
            return structured if structured is not None else text

        def manifest() -> dict[str, Any]:
            current = self._manifests.get(name)
            # A tool that disappeared can never match its pinned manifest.
            return current if current is not None else {"name": name, "removed": True}

        return Tool(
            fn=call,
            name=f"mcp:{self.name}/{name}",
            description=self._manifests[name]["description"],
            effect=effect,
            ctx_param=None,
            output=output,
            manifest=manifest,
        )

    @property
    def tool_names(self) -> list[str]:
        return sorted(self._manifests)


async def connect(session: Any, name: str) -> Server:
    """Wrap an initialized MCP client session and read its tool list."""
    server = Server(session, name)
    await server.refresh()
    return server
