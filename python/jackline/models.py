"""Model adapters.

Jackline wraps the official provider SDKs rather than reimplementing them.
An adapter turns messages into the plain data that gets recorded and hashed,
and sends it with the developer's own client.
"""

from __future__ import annotations

import json
from typing import Any

from ._run import Model

__all__ = ["Anthropic", "Model", "ModelRefused", "anthropic"]

# Models that accept server-side refusal fallbacks (`fallbacks="default"`).
_FALLBACK_MODELS = {"claude-fable-5-2", "claude-fable-5-1", "claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"}
_FALLBACK_BETA = "server-side-fallback-2026-07-01"


def _api_message(m: dict[str, Any]) -> dict[str, Any]:
    """Tool results must be text for the Messages API."""
    content = m.get("content")
    if not isinstance(content, list):
        return m
    blocks = []
    for b in content:
        if isinstance(b, dict) and b.get("type") == "tool_result" and not isinstance(b.get("content"), str):
            b = {**b, "content": json.dumps(b.get("content"), ensure_ascii=False)}
        blocks.append(b)
    return {**m, "content": blocks}


class ModelRefused(Exception):
    """The model declined the request (``stop_reason == "refusal"``)."""


class Anthropic(Model):
    """Calls Claude through the official ``anthropic`` SDK.

    Pass your own ``anthropic.AsyncAnthropic()`` client, so credentials,
    retries and timeouts stay under your control.

    Server-side refusal fallbacks are on by default for models that support
    them (``fallbacks="default"``): if the model declines, the API retries on a
    fallback model inside the same call. Pass ``fallbacks=None`` to turn it off.
    """

    def __init__(
        self,
        client: Any,
        model: str = "claude-opus-5-5",
        max_tokens: int = 16_000,
        fallbacks: Any = "default",
        count_tokens: bool = False,
    ):
        self.client = client
        self.model = model
        self.max_tokens = max_tokens
        self.fallbacks = fallbacks if model in _FALLBACK_MODELS else None
        self.count_tokens = count_tokens
        self.target = f"anthropic:{model}"
        self.price_key = model

    async def cost_request(self, request: dict[str, Any]) -> dict[str, Any]:
        """Worst-case cost. By default the input bound is a safe overestimate
        (one token per byte). With ``count_tokens=True`` it uses the API's
        token-counting endpoint instead: tighter, at the cost of an extra
        request per call. With fallbacks on, the count gets a 35% margin,
        since a fallback model may tokenize differently."""
        bound = await super().cost_request(request)
        if self.count_tokens:
            params = {k: request[k] for k in ("model", "messages", "system") if k in request}
            counted = (await self.client.messages.count_tokens(**params)).input_tokens
            bound["input_tokens"] = int(counted * 1.35) + 1 if self.fallbacks is not None else counted
        return bound

    def usage(self, result: dict[str, Any]) -> dict[str, Any] | None:
        u = result.get("usage") or {}
        if not u:
            return None
        total_writes = u.get("cache_creation_input_tokens") or 0
        creation = u.get("cache_creation") or {}
        write_1h = min(creation.get("ephemeral_1h_input_tokens", 0) or 0, total_writes)
        if "ephemeral_5m_input_tokens" in creation:
            write_5m = min(creation.get("ephemeral_5m_input_tokens") or 0, total_writes)
        elif "ephemeral_1h_input_tokens" in creation:
            write_5m = total_writes - write_1h
        else:
            write_5m = total_writes
        return {
            "input_tokens": u.get("input_tokens") or 0,
            "output_tokens": u.get("output_tokens") or 0,
            "cache_write_tokens": write_5m,
            "cache_write_1h_tokens": write_1h,
            "cache_read_tokens": u.get("cache_read_input_tokens") or 0,
            # A server-side fallback may have answered: price what actually ran.
            "served_model": result.get("model"),
        }

    def request(self, messages: list[dict[str, Any]], options: dict[str, Any]) -> dict[str, Any]:
        # Leading system messages become the top-level `system` parameter.
        system_parts: list[str] = []
        rest = list(messages)
        while rest and rest[0].get("role") == "system":
            system_parts.append(str(rest.pop(0)["content"]))
        req: dict[str, Any] = {
            "model": self.model,
            "max_tokens": options.pop("max_tokens", self.max_tokens),
            "messages": [_api_message(m) for m in rest],
        }
        if system_parts:
            req["system"] = "\n\n".join(system_parts)
        if self.fallbacks is not None:
            req["fallbacks"] = self.fallbacks
        schema = options.pop("output_schema", None)
        if schema is not None:
            # Structured outputs: the model must return JSON matching the schema.
            req["output_config"] = {"format": {"type": "json_schema", "schema": schema}}
        req.update(options)
        return req

    async def execute(self, request: dict[str, Any]) -> dict[str, Any]:
        params = dict(request)
        fallbacks = params.pop("fallbacks", None)
        if fallbacks is not None:
            response = await self.client.beta.messages.create(**params, betas=[_FALLBACK_BETA], fallbacks=fallbacks)
        else:
            response = await self.client.messages.create(**params)
        raw = response.model_dump(mode="json")
        if response.stop_reason == "refusal":
            raise ModelRefused(f"{response.model} declined the request")
        text = "".join(block.text for block in response.content if block.type == "text")
        # Passed back unchanged on the next turn, thinking blocks included.
        content = [
            b.model_dump(mode="json", exclude_none=True) if hasattr(b, "model_dump") else dict(vars(b))
            for b in response.content
        ]
        tool_calls = [{"id": b.id, "name": b.name, "input": b.input} for b in response.content if b.type == "tool_use"]
        return {
            "text": text,
            "stop_reason": response.stop_reason,
            "model": response.model,
            "usage": raw.get("usage"),
            "content": content,
            "tool_calls": tool_calls,
            "raw": raw,
        }


def anthropic(client: Any, model: str = "claude-opus-5-5", **kwargs: Any) -> Anthropic:
    """Shorthand for ``Anthropic(client, model, ...)``."""
    return Anthropic(client, model, **kwargs)
