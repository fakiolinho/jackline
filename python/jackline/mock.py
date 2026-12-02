"""Test doubles. Mocked effects pass through the kernel and are journaled like
real ones, marked as mocked (spec G7)."""

from __future__ import annotations

from typing import Any, Iterable

from ._run import Model

__all__ = ["MockModel", "model"]


class MockModel(Model):
    """A model that answers from a script.

    Each response is a string (the reply text), a dict (the full result), or an
    exception instance to raise. ``calls`` records every request it received.
    """

    mocked = True

    def __init__(self, responses: Iterable[Any], name: str = "mock"):
        self._responses = list(responses)
        self.target = f"mock:{name}"
        self.calls: list[dict[str, Any]] = []

    async def execute(self, request: dict[str, Any]) -> dict[str, Any]:
        self.calls.append(request)
        if not self._responses:
            raise AssertionError(f"{self.target} received more calls than scripted responses")
        response = self._responses.pop(0)
        if isinstance(response, BaseException):
            raise response
        if isinstance(response, str):
            return {"text": response, "stop_reason": "end_turn", "model": self.target, "usage": None, "raw": None}
        return dict(response)


def model(responses: Iterable[Any], name: str = "mock") -> MockModel:
    return MockModel(responses, name)
