"""Journal edits the hash chain alone can't show: added fields, a changed
kind, removed last entries, and (with a journal key) a rewritten head."""

from __future__ import annotations

import sqlite3

import pytest

import jackline as jl


@jl.tool(effect="read_only")
async def lookup(order: str) -> dict:
    return {"order": order, "status": "shipped"}


async def agent(run: jl.Run, order: str) -> str:
    result = await run.call(lookup, order=order)
    return run.reveal(result)["status"]


async def record(db, run_id: str = "r1") -> None:
    result = await jl.start(agent, "A-1", run_id=run_id, journal=db)
    assert result.status == "completed"


def edit(db, sql: str) -> None:
    with sqlite3.connect(db) as conn:
        conn.execute(sql)


async def test_an_added_field_is_detected(tmp_path):
    db = tmp_path / "runs.db"
    await record(db)
    edit(db, "UPDATE entries SET body = json_set(body, '$.approved_by', 'mallory') WHERE kind = 'intent'")
    with pytest.raises(jl.JournalTampered, match="approved_by"):
        jl.journal.entries("r1", journal=db)
    with pytest.raises(jl.JournalTampered):
        await jl.replay(agent, "r1", journal=db)


async def test_a_changed_kind_is_detected(tmp_path):
    db = tmp_path / "runs.db"
    await record(db)
    edit(db, "UPDATE entries SET kind = 'refused' WHERE kind = 'intent'")
    with pytest.raises(jl.JournalTampered, match="kind"):
        jl.journal.entries("r1", journal=db)


async def test_removing_the_last_entries_is_detected(tmp_path):
    db = tmp_path / "runs.db"
    await record(db)
    edit(db, "DELETE FROM entries WHERE kind = 'run_ended'")
    with pytest.raises(jl.JournalTampered, match="entries were removed"):
        jl.journal.entries("r1", journal=db)
    with pytest.raises(jl.JournalTampered):
        await jl.resume(agent, "r1", journal=db)


async def test_a_journal_key_signs_run_heads(tmp_path, monkeypatch):
    db = tmp_path / "runs.db"
    monkeypatch.setenv("JACKLINE_JOURNAL_KEY", "a long random secret for this test")
    await record(db)
    assert len(jl.journal.entries("r1", journal=db)) > 0
    # Truncate and move the head to match, without the key.
    edit(db, "DELETE FROM entries WHERE kind = 'run_ended'")
    edit(
        db,
        "UPDATE heads SET seq = seq - 1, hash = (SELECT hash FROM entries e WHERE e.run_id = heads.run_id ORDER BY seq DESC LIMIT 1)",
    )
    with pytest.raises(jl.JournalTampered, match="signature"):
        jl.journal.entries("r1", journal=db)
    # Without the key, that edit can't be told apart from a crashed run.
    monkeypatch.delenv("JACKLINE_JOURNAL_KEY")
    assert len(jl.journal.entries("r1", journal=db)) > 0
