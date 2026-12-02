"""M1: record runs, replay them offline with zero external calls, and detect divergence."""

from __future__ import annotations

import asyncio
import random
import sqlite3

import pytest

import jackline as jl

# ---------------------------------------------------------------- a small agent


class Counter:
    def __init__(self):
        self.calls = 0


SEARCH_CALLS = Counter()


@jl.tool(effect="read_only")
async def search_docs(query: str) -> list[str]:
    SEARCH_CALLS.calls += 1
    await asyncio.sleep(random.random() / 100)  # finish in a random order under gather
    return [f"doc about {query}"]


@jl.tool(effect="idempotent")
async def create_ticket(title: str, ctx: jl.EffectContext) -> dict:
    return {"id": "T-1", "title": title, "key": ctx.idempotency_key}


@jl.tool(effect="read_only")
def broken_lookup(x: int) -> int:
    raise RuntimeError("upstream is down")


def make_model():
    return jl.mock.model(["Rotate it under Settings → Keys.", "Filed."], name="support")


async def support_agent(run: jl.Run, question: str, model=None) -> dict:
    model = model or make_model()
    started = run.now()
    a, _b = await run.gather(
        run.call(search_docs, query=question),
        run.call(search_docs, query="security policy"),
    )
    reply = await run.llm(model, [jl.system("Answer briefly."), jl.user(question), jl.user(a)])
    ticket = await run.call(create_ticket, title=reply.text)
    await run.llm(model, [jl.user("Confirm"), jl.user(ticket.id)])
    return {"answer": run.reveal(reply.text), "ticket": run.reveal(ticket.id), "t": started, "n": run.random()}


class ForbiddenModel(jl.Model):
    """A model that fails the test if it is ever called."""

    target = "mock:support"

    async def execute(self, request):
        raise AssertionError("replay must not call the model")


# ---------------------------------------------------------------- recording and replay


async def test_record_then_replay_with_zero_external_calls(tmp_path):
    db = tmp_path / "runs.db"
    live = await jl.start(support_agent, "How do I rotate a key?", run_id="r1", journal=db)
    assert live.status == "completed", live.error
    assert live.value["ticket"] == "T-1"

    SEARCH_CALLS.calls = 0

    async def replay_agent(run, question):
        return await support_agent(run, question, model=ForbiddenModel())

    replayed = await jl.replay(replay_agent, "r1", journal=db)
    assert replayed.status == "completed", replayed.error
    assert replayed.value == live.value  # same answer, same clock, same random number
    assert SEARCH_CALLS.calls == 0  # no tool ran


async def test_journal_is_hash_chained_and_write_ahead(tmp_path):
    db = tmp_path / "runs.db"
    await jl.start(support_agent, "q", run_id="r1", journal=db)
    entries = jl.journal.entries("r1", journal=db)
    kinds = [e["kind"] for e in entries]
    assert kinds[0] == "run_started" and kinds[-1] == "run_ended"
    # Every result is preceded by its intent.
    seen_intents = set()
    for e in entries:
        if e["kind"] == "intent":
            seen_intents.add(e["effect_id"])
        if e["kind"] == "result":
            assert e["effect_id"] in seen_intents
    ticket_intent = next(e for e in entries if e["kind"] == "intent" and e["target"] == "create_ticket")
    assert ticket_intent["effect_class"] == "idempotent"
    assert len(ticket_intent["idempotency_key"]) == 32


async def test_edited_journal_is_detected(tmp_path):
    db = tmp_path / "runs.db"
    await jl.start(support_agent, "q", run_id="r1", journal=db)
    with sqlite3.connect(db) as conn:
        conn.execute("UPDATE entries SET body = replace(body, 'T-1', 'T-9') WHERE kind = 'result'")
    with pytest.raises(jl.JournalTampered):
        jl.journal.entries("r1", journal=db)
    with pytest.raises(jl.JournalTampered):
        await jl.replay(support_agent, "r1", journal=db)


# ---------------------------------------------------------------- divergence


async def test_changed_tool_argument_diverges_and_names_the_call(tmp_path):
    db = tmp_path / "runs.db"
    await jl.start(support_agent, "q", run_id="r1", journal=db)

    async def changed(run, question):
        await run.gather(run.call(search_docs, query=question), run.call(search_docs, query="PRIVACY policy"))

    with pytest.raises(jl.Divergence) as info:
        await jl.replay(changed, "r1", journal=db)
    msg = str(info.value)
    assert "root/0/1#0" in msg and "security policy" in msg and "PRIVACY policy" in msg


async def test_skipping_recorded_calls_diverges(tmp_path):
    db = tmp_path / "runs.db"
    await jl.start(support_agent, "q", run_id="r1", journal=db)

    async def lazy(run, question):
        run.now()
        return {}

    with pytest.raises(jl.Divergence, match="without making recorded calls"):
        await jl.replay(lazy, "r1", journal=db)


async def test_extra_call_diverges(tmp_path):
    db = tmp_path / "runs.db"

    async def one_call(run):
        await run.call(search_docs, query="x")

    async def two_calls(run):
        await run.call(search_docs, query="x")
        await run.call(search_docs, query="y")

    await jl.start(one_call, run_id="r1", journal=db)
    with pytest.raises(jl.Divergence, match="no call at that position"):
        await jl.replay(two_calls, "r1", journal=db)


async def test_different_result_from_same_calls_diverges(tmp_path):
    db = tmp_path / "runs.db"

    async def agent(run):
        hits = await run.call(search_docs, query="x")
        return run.reveal(hits)

    async def agent_with_host_nondeterminism(run):
        await run.call(search_docs, query="x")
        return random.random()  # not recorded: breaks replay

    await jl.start(agent, run_id="r1", journal=db)
    with pytest.raises(jl.Divergence, match="different result"):
        await jl.replay(agent_with_host_nondeterminism, "r1", journal=db)


# ---------------------------------------------------------------- failures, handles, misc


async def test_tool_failure_is_recorded_and_replayed_identically(tmp_path):
    db = tmp_path / "runs.db"

    async def agent(run):
        try:
            await run.call(broken_lookup, x=1)
        except jl.EffectFailed as exc:
            return f"handled {exc.error_type}: {exc.message}"

    live = await jl.start(agent, run_id="r1", journal=db)
    replayed = await jl.replay(agent, "r1", journal=db)
    assert live.value == replayed.value == "handled RuntimeError: upstream is down"


async def test_failed_agent_is_recorded_as_failed(tmp_path):
    db = tmp_path / "runs.db"

    async def agent(run):
        raise ValueError("bad input")

    result = await jl.start(agent, run_id="r1", journal=db)
    assert result.status == "failed" and isinstance(result.error, ValueError)
    assert jl.journal.entries("r1", journal=db)[-1]["status"] == "failed"


async def test_handles_refuse_to_act_like_plain_values():
    async def agent(run):
        hits = await run.call(search_docs, query="x")
        with pytest.raises(jl.HandleMisuse):
            f"{hits}"
        with pytest.raises(jl.HandleMisuse):
            bool(hits)
        assert run.reveal(hits[0]) == "doc about x"
        return "ok"

    result = await jl.start(agent, run_id="r1", journal=jl.journal.memory())
    assert result.value == "ok", result.error


async def test_run_ids_cannot_be_reused(tmp_path):
    db = tmp_path / "runs.db"

    async def agent(run):
        return 1

    await jl.start(agent, run_id="r1", journal=db)
    with pytest.raises(jl.RunExists):
        await jl.start(agent, run_id="r1", journal=db)


async def test_replaying_unknown_run(tmp_path):
    with pytest.raises(jl.RunNotFound):
        await jl.replay(support_agent, "nope", journal=tmp_path / "runs.db")


async def test_mocked_effects_are_journaled_as_mocked(tmp_path):
    db = tmp_path / "runs.db"
    await jl.start(support_agent, "q", run_id="r1", journal=db)
    llm_intents = [
        e for e in jl.journal.entries("r1", journal=db) if e["kind"] == "intent" and e["effect_kind"] == "llm"
    ]
    assert llm_intents and all(e["mocked"] for e in llm_intents)
