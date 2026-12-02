"""Test doubles. Mocked effects pass through the kernel and are journaled like
real ones, marked as mocked (spec G7)."""

from __future__ import annotations

import json
from collections.abc import Iterable
from typing import Any

from ._run import Model

__all__ = ["MockModel", "model", "tool_call"]


class MockModel(Model):
    """A model that answers from a script.

    Each response is a string (the reply text), a dict (the full result, which
    may include ``usage``), or an exception instance to raise. ``calls``
    records every request it received.

    ``price_as`` makes the mock cost money as if it were that model (for
    example ``"claude-opus-5-5"``), so budget behaviour can be tested without
    an API key. Without ``usage`` in a response, usage is simulated: about four
    bytes per input token and four characters per output token.
    """

    mocked = True

    def __init__(
        self, responses: Iterable[Any], name: str = "mock", price_as: str | None = None, max_tokens: int = 1024
    ):
        self._responses = list(responses)
        self.target = f"mock:{name}"
        self.price_key = price_as
        self.default_max_tokens = max_tokens
        self.calls: list[dict[str, Any]] = []

    async def execute(self, request: dict[str, Any]) -> dict[str, Any]:
        self.calls.append(request)
        if not self._responses:
            raise AssertionError(f"{self.target} received more calls than scripted responses")
        response = self._responses.pop(0)
        if isinstance(response, BaseException):
            raise response
        if isinstance(response, str):
            response = {"text": response, "stop_reason": "end_turn"}
        response = dict(response)
        calls = response.get("tool_calls") or []
        response.setdefault("tool_calls", calls)
        response.setdefault(
            "content",
            ([{"type": "text", "text": response["text"]}] if response.get("text") else [])
            + [{"type": "tool_use", "id": c["id"], "name": c["name"], "input": c.get("input", {})} for c in calls],
        )
        response.setdefault("stop_reason", "tool_use" if calls else "end_turn")
        response.setdefault("text", "")
        response.setdefault("model", self.price_key or self.target)
        response.setdefault("raw", None)
        if "usage" not in response:
            prompt_bytes = len(json.dumps(request.get("messages", []), ensure_ascii=False).encode())
            response["usage"] = {
                "input_tokens": prompt_bytes // 4 + 1,
                "output_tokens": min(
                    len(response.get("text", "")) // 4 + 1, int(request.get("max_tokens", self.default_max_tokens))
                ),
            }
        return response

    def usage(self, result: dict[str, Any]) -> dict[str, Any] | None:
        u = result.get("usage")
        return None if u is None else {**u, "served_model": self.price_key}


def model(
    responses: Iterable[Any], name: str = "mock", price_as: str | None = None, max_tokens: int = 1024
) -> MockModel:
    return MockModel(responses, name, price_as, max_tokens)


_ids = iter(range(1, 1_000_000))


def tool_call(name: str, text: str = "", **input: Any) -> dict[str, Any]:
    """A scripted reply in which the model calls one tool."""
    return {"text": text, "tool_calls": [{"id": f"toolu_mock_{next(_ids)}", "name": name, "input": input}]}
