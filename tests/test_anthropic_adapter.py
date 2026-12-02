"""The Anthropic adapter, tested against a fake client (no API calls, no cost)."""

from __future__ import annotations

from types import SimpleNamespace

import pytest

import jackline as jl
from jackline.models import ModelRefused


class FakeMessages:
    def __init__(self, stop_reason="end_turn"):
        self.calls = []
        self.stop_reason = stop_reason

    async def create(self, **kwargs):
        self.calls.append(kwargs)
        content = [SimpleNamespace(type="thinking", text=None), SimpleNamespace(type="text", text="Hello"),
                   SimpleNamespace(type="text", text=" there")]
        raw = {"id": "msg_1", "usage": {"input_tokens": 10, "output_tokens": 3}}
        return SimpleNamespace(
            content=content, stop_reason=self.stop_reason, model=kwargs["model"],
            model_dump=lambda mode="json": raw,
        )


def fake_client(stop_reason="end_turn"):
    messages, beta_messages = FakeMessages(stop_reason), FakeMessages(stop_reason)
    return SimpleNamespace(messages=messages, beta=SimpleNamespace(messages=beta_messages)), messages, beta_messages


async def test_opus_uses_server_side_fallbacks_by_default():
    client, plain, beta = fake_client()
    claude = jl.models.anthropic(client)

    async def agent(run):
        reply = await run.llm(claude, [jl.system("Be brief."), jl.user("Hi")])
        return run.reveal(reply)

    result = await jl.start(agent, run_id="r", journal=jl.journal.memory())
    assert result.status == "completed", result.error
    assert result.value["text"] == "Hello there"
    assert result.value["usage"] == {"input_tokens": 10, "output_tokens": 3}
    assert not plain.calls
    call = beta.calls[0]
    assert call["model"] == "claude-opus-5-5"
    assert call["system"] == "Be brief."
    assert call["messages"] == [{"role": "user", "content": "Hi"}]
    assert call["betas"] == ["server-side-fallback-2026-07-01"] and call["fallbacks"] == "default"


async def test_fallbacks_can_be_turned_off():
    client, plain, beta = fake_client()
    claude = jl.models.anthropic(client, fallbacks=None, max_tokens=500)

    async def agent(run):
        await run.llm(claude, [jl.user("Hi")])

    await jl.start(agent, run_id="r", journal=jl.journal.memory())
    assert not beta.calls and plain.calls[0]["max_tokens"] == 500 and "fallbacks" not in plain.calls[0]


async def test_refusal_is_recorded_as_a_failed_effect():
    client, _, _ = fake_client(stop_reason="refusal")
    claude = jl.models.anthropic(client)

    async def agent(run):
        await run.llm(claude, [jl.user("Hi")])

    result = await jl.start(agent, run_id="r", journal=jl.journal.memory())
    assert result.status == "failed"
    assert isinstance(result.error, jl.EffectFailed) and result.error.error_type == "ModelRefused"
    assert isinstance(result.error.__cause__, ModelRefused)
