"""Model adapters.

Jackline wraps the official provider SDKs rather than reimplementing them.
An adapter turns messages into the plain data that gets recorded and hashed,
and sends it with the developer's own client.
"""

from __future__ import annotations

from typing import Any

from ._run import Model

__all__ = ["Model", "Anthropic", "anthropic", "ModelRefused"]

# Models that accept server-side refusal fallbacks (`fallbacks="default"`).
_FALLBACK_MODELS = {"claude-fable-5-2", "claude-fable-5-1", "claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"}
_FALLBACK_BETA = "server-side-fallback-2026-07-01"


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

    def __init__(self, client: Any, model: str = "claude-opus-5-5", max_tokens: int = 16_000, fallbacks: Any = "default"):
        self.client = client
        self.model = model
        self.max_tokens = max_tokens
        self.fallbacks = fallbacks if model in _FALLBACK_MODELS else None
        self.target = f"anthropic:{model}"

    def request(self, messages: list[dict[str, Any]], options: dict[str, Any]) -> dict[str, Any]:
        # Leading system messages become the top-level `system` parameter.
        system_parts: list[str] = []
        rest = list(messages)
        while rest and rest[0].get("role") == "system":
            system_parts.append(str(rest.pop(0)["content"]))
        req: dict[str, Any] = {
            "model": self.model,
            "max_tokens": options.pop("max_tokens", self.max_tokens),
            "messages": rest,
        }
        if system_parts:
            req["system"] = "\n\n".join(system_parts)
        if self.fallbacks is not None:
            req["fallbacks"] = self.fallbacks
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
        return {
            "text": text,
            "stop_reason": response.stop_reason,
            "model": response.model,
            "usage": raw.get("usage"),
            "raw": raw,
        }


def anthropic(client: Any, model: str = "claude-opus-5-5", **kwargs: Any) -> Anthropic:
    """Shorthand for ``Anthropic(client, model, ...)``."""
    return Anthropic(client, model, **kwargs)
