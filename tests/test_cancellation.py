"""Cancellation cleans up kernel state and journals the ended run/effect."""

from __future__ import annotations

import asyncio

import pytest

import jackline as jl


async def test_cancelling_a_run_marks_the_effect_and_run_failed(tmp_path):
    journal = tmp_path / "cancelled.db"
    started = asyncio.Event()

    @jl.tool(effect="read_only")
    async def block():
        started.set()
        await asyncio.Event().wait()
        return "never"

    async def agent(run: jl.Run):
        return run.reveal(await run.call(block))

    task = asyncio.create_task(jl.start(agent, journal=journal, run_id="cancel-run"))
    await asyncio.wait_for(started.wait(), timeout=2)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    entries = jl.journal.entries("cancel-run", journal=journal)
    assert entries[-1]["kind"] == "run_ended"
    assert entries[-1]["status"] == "failed"
    result_entries = [e for e in entries if e["kind"] == "result"]
    assert result_entries and result_entries[-1]["outcome"]["error_type"] == "CancelledError"
