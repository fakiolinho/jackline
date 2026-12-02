"""The Anthropic adapter, tested against a fake client (no API calls, no cost)."""

from __future__ import annotations

from types import SimpleNamespace

import pytest

import jackline as jl
from jackline.models import ModelRefused


class FakeMessages:
    def __init__(self, stop_reason="end_turn", served_model=None):
        self.calls = []
        self.counted = []
        self.stop_reason = stop_reason
        self.served_model = served_model

    async def create(self, **kwargs):
        self.calls.append(kwargs)
        content = [
            SimpleNamespace(type="thinking", text=None),
            SimpleNamespace(type="text", text="Hello"),
            SimpleNamespace(type="text", text=" there"),
        ]
        raw = {"id": "msg_1", "usage": {"input_tokens": 10, "output_tokens": 3}}
        return SimpleNamespace(
            content=content,
            stop_reason=self.stop_reason,
            model=self.served_model or kwargs["model"],
            model_dump=lambda mode="json": raw,
        )

    async def count_tokens(self, **kwargs):
        self.counted.append(kwargs)
        return SimpleNamespace(input_tokens=1_234)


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


# ---------------------------------------------------------------- M2: costs


async def test_spend_is_priced_from_reported_usage():
    client, _, _ = fake_client()
    claude = jl.models.anthropic(client, fallbacks=None)

    async def agent(run):
        await run.llm(claude, [jl.user("Hi")])

    result = await jl.start(agent, run_id="r", journal=jl.journal.memory(), budget=jl.Budget(usd=1.0))
    # 10 input × $4 + 3 output × $20 per MTok = 100 micro-dollars.
    assert result.spent == {"usd": 0.0001, "input_tokens": 10, "output_tokens": 3, "steps": 1}


async def test_a_fallback_answer_is_priced_at_the_model_that_served_it():
    messages, beta = FakeMessages(), FakeMessages(served_model="claude-opus-4-8")
    client = SimpleNamespace(messages=messages, beta=SimpleNamespace(messages=beta))
    claude = jl.models.anthropic(client)  # fallbacks on

    async def agent(run):
        await run.llm(claude, [jl.user("Hi")])

    result = await jl.start(agent, run_id="r", journal=jl.journal.memory(), budget=jl.Budget(usd=1.0))
    # Opus 4.8 rates: 10 × $5 + 3 × $25 = 125 micro-dollars.
    assert result.spent["usd"] == 0.000125


@pytest.mark.parametrize("fallbacks, expected", [(None, 1_234), ("default", int(1_234 * 1.35) + 1)])
async def test_exact_token_counting_tightens_the_bound(fallbacks, expected):
    client, plain, _ = fake_client()
    claude = jl.models.anthropic(client, fallbacks=fallbacks, count_tokens=True)
    db = jl.journal.memory()

    async def agent(run):
        await run.llm(claude, [jl.system("Be brief."), jl.user("Hi")])

    await jl.start(agent, run_id="r", journal=db, budget=jl.Budget(usd=1.0))
    assert plain.counted[0] == {
        "model": "claude-opus-5-5",
        "messages": [{"role": "user", "content": "Hi"}],
        "system": "Be brief.",
    }
    intent = next(e for e in jl.journal.entries("r", journal=db) if e["kind"] == "intent")
    assert intent["cost_bound"]["input_tokens"] == expected


# ---------------------------------------------------------------- M3: structured output


async def test_typed_output_uses_structured_outputs_and_validates():
    from typing import Literal

    from pydantic import BaseModel

    class Triage(BaseModel):
        category: Literal["refund", "other"]

    class JsonMessages(FakeMessages):
        async def create(self, **kwargs):
            resp = await super().create(**kwargs)
            resp.content = [SimpleNamespace(type="text", text='{"category": "refund"}')]
            return resp

    plain = JsonMessages()
    client = SimpleNamespace(messages=plain, beta=SimpleNamespace(messages=JsonMessages()))
    claude = jl.models.anthropic(client, fallbacks=None)

    async def agent(run):
        triage = await run.llm(claude, [jl.user("My order broke")], output=Triage)
        return run.reveal(triage.category)

    result = await jl.start(agent, run_id="r", journal=jl.journal.memory())
    assert result.value == "refund", result.error
    fmt = plain.calls[0]["output_config"]["format"]
    assert fmt["type"] == "json_schema" and fmt["schema"]["additionalProperties"] is False
