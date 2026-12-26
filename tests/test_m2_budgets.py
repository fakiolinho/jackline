"""M2: hard budgets. Worst-case reservation, refusals that replay identically,
sub-runs carved from their parent, deadlines, oversized tool results."""

from __future__ import annotations

import asyncio

import pytest

import jackline as jl


def opus_mock(n: int = 100, max_tokens: int = 4_000):
    """A mock that costs money like Claude Opus 5.5 and reports real-looking usage."""
    # Realistic usage: input well within the prompt's bound, output at max_tokens.
    reply = {
        "text": "still working…",
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 40, "output_tokens": max_tokens},
    }
    return jl.mock.model([reply] * n, name="opus", price_as="claude-opus-5-5", max_tokens=max_tokens)


async def runaway_agent(run: jl.Run, model=None) -> int:
    """Keeps calling the model until something stops it."""
    model = model or opus_mock()
    calls = 0
    try:
        while True:
            await run.llm(model, [jl.user("Keep going.")])
            calls += 1
    except jl.BudgetExceeded:
        return calls


async def test_a_runaway_loop_stops_before_it_overspends():
    result = await jl.start(runaway_agent, budget=jl.Budget(usd=1.00), journal=jl.journal.memory())
    assert result.status == "completed", result.error
    assert result.spent["usd"] <= 1.00
    # Actual per call: 40 × $4 + 4,000 × $20 per MTok = $0.08016. Reserved per call:
    # about 320 input tokens × $5 (cache-write rate) + 4,000 × $20 = about $0.0816.
    # The loop stops when the next worst case no longer fits, without going over.
    assert result.value == 12
    assert 1.00 - result.spent["usd"] < 0.0816


async def test_the_refusal_replays_at_the_same_point(tmp_path):
    db = tmp_path / "runs.db"
    live = await jl.start(runaway_agent, budget=jl.Budget(usd=1.00), journal=db, run_id="r")

    class NoCalls(jl.Model):
        target = "mock:opus"

        async def execute(self, request):
            raise AssertionError("replay called the model")

    replayed = await jl.replay(lambda run: runaway_agent(run, NoCalls()), "r", journal=db)
    assert replayed.value == live.value
    refused = [e for e in jl.journal.entries("r", journal=db) if e["kind"] == "refused"]
    assert len(refused) == 1 and refused[0]["refusal"]["code"] == "budget"


async def test_refusal_explains_itself():
    async def agent(run):
        with pytest.raises(jl.BudgetExceeded) as info:
            await run.llm(opus_mock(), [jl.user("hi")])
        e = info.value
        assert e.code == "budget" and e.dimension == "usd_micros" and e.needed > e.available
        assert "worst case" in e.message and "$" in e.message
        return "ok"

    result = await jl.start(agent, budget=jl.Budget(usd=0.01), journal=jl.journal.memory())
    assert result.value == "ok", result.error


async def test_remaining_is_visible_and_replays_identically(tmp_path):
    db = tmp_path / "runs.db"

    async def agent(run):
        before = run.remaining
        await run.llm(opus_mock(), [jl.user("hi")])
        after = run.remaining
        return [before["usd"], after["usd"], run.spent["usd"], after["steps"]]

    live = await jl.start(agent, budget=jl.Budget(usd=2.00, steps=10), journal=db, run_id="r")
    before, after, spent, steps = live.value
    assert before == 2.00 and spent == pytest.approx(0.08016) and after == pytest.approx(2.00 - 0.08016)
    assert steps == 9
    replayed = await jl.replay(agent, "r", journal=db)
    assert replayed.value == live.value


async def test_steps_limit():
    @jl.tool(effect="read_only")
    def ping() -> str:
        return "pong"

    async def agent(run):
        n = 0
        try:
            while True:
                await run.call(ping)
                n += 1
        except jl.BudgetExceeded as e:
            assert e.dimension == "steps"
            return n

    result = await jl.start(agent, budget=jl.Budget(steps=3), journal=jl.journal.memory())
    assert result.value == 3


async def test_tool_costs_count_against_money():
    @jl.tool(effect="read_only", cost=0.40)
    def paid_search(q: str) -> str:
        return "result"

    async def agent(run):
        await run.call(paid_search, q="a")
        await run.call(paid_search, q="b")
        with pytest.raises(jl.BudgetExceeded):
            await run.call(paid_search, q="c")
        return run.spent["usd"]

    result = await jl.start(agent, budget=jl.Budget(usd=1.00), journal=jl.journal.memory())
    assert result.value == pytest.approx(0.80)


# ---------------------------------------------------------------- sub-runs


async def test_sub_runs_get_a_slice_and_return_the_rest():
    async def agent(run):
        async with run.spawn(jl.Budget(usd=0.30)) as research:
            assert run.remaining["usd"] == pytest.approx(0.70)
            n = await runaway_agent(research, opus_mock())  # stopped by the child's slice
            child_spent = research.spent["usd"]
        return [n, child_spent, run.remaining["usd"]]

    result = await jl.start(agent, budget=jl.Budget(usd=1.00), journal=jl.journal.memory())
    n, child_spent, parent_left = result.value
    assert child_spent <= 0.30 and n == 3
    assert parent_left == pytest.approx(1.00 - child_spent)


async def test_a_sub_run_bigger_than_what_is_left_is_refused():
    async def agent(run):
        with pytest.raises(jl.BudgetExceeded):
            run.spawn(jl.Budget(usd=5.00))
        return "ok"

    result = await jl.start(agent, budget=jl.Budget(usd=1.00), journal=jl.journal.memory())
    assert result.value == "ok", result.error


async def test_sub_runs_replay(tmp_path):
    db = tmp_path / "runs.db"

    async def agent(run):
        results = []
        for _ in range(2):
            with run.spawn(jl.Budget(usd=0.20)) as child:
                results.append(await runaway_agent(child, opus_mock()))
        return results

    live = await jl.start(agent, budget=jl.Budget(usd=1.00), journal=db, run_id="r")
    replayed = await jl.replay(agent, "r", journal=db)
    assert replayed.value == live.value == [2, 2]


async def test_sub_runs_in_parallel_branches(tmp_path):
    db = tmp_path / "runs.db"

    async def worker(run, name):
        async with run.spawn(jl.Budget(usd=0.25)) as child:
            await child.llm(opus_mock(), [jl.user(name)])
            return name

    async def agent(run):
        return await run.gather(worker(run, "a"), worker(run, "b"), worker(run, "c"))

    live = await jl.start(agent, budget=jl.Budget(usd=1.00), journal=db, run_id="r")
    assert live.value == ["a", "b", "c"], live.error
    replayed = await jl.replay(agent, "r", journal=db)
    assert replayed.value == live.value


# ---------------------------------------------------------------- deadlines, sizes, prices


async def test_a_call_still_running_at_the_deadline_is_cut_off(tmp_path):
    db = tmp_path / "runs.db"

    @jl.tool(effect="read_only")
    async def slow_report() -> str:
        await asyncio.sleep(5)
        return "done"

    async def agent(run):
        try:
            await run.call(slow_report)
        except jl.DeadlineExceeded:
            return "stopped"

    live = await jl.start(agent, budget=jl.Budget(seconds=0.2), journal=db, run_id="r")
    assert live.value == "stopped"
    replayed = await jl.replay(agent, "r", journal=db)
    assert replayed.value == "stopped"


async def test_a_synchronous_tool_is_cut_off_at_the_deadline(tmp_path):
    import threading
    import time

    db = tmp_path / "runs.db"
    release = threading.Event()

    @jl.tool(effect="read_only")
    def slow_sync() -> str:
        release.wait(5)
        return "done"

    async def agent(run):
        try:
            await run.call(slow_sync)
        except jl.DeadlineExceeded:
            return "stopped"

    started = time.monotonic()
    try:
        live = await jl.start(agent, budget=jl.Budget(seconds=0.05), journal=db, run_id="r-sync")
        elapsed = time.monotonic() - started
        assert live.value == "stopped"
        assert elapsed < 0.4, f"sync tool blocked the deadline (elapsed {elapsed:.2f}s)"
        replayed = await jl.replay(agent, "r-sync", journal=db)
        assert replayed.value == "stopped"
    finally:
        release.set()


async def test_no_new_calls_after_the_deadline():
    @jl.tool(effect="read_only")
    def ping() -> str:
        return "pong"

    async def agent(run):
        await asyncio.sleep(0.25)
        with pytest.raises(jl.DeadlineExceeded):
            await run.call(ping)
        return "ok"

    result = await jl.start(agent, budget=jl.Budget(seconds=0.2), journal=jl.journal.memory())
    assert result.value == "ok", result.error


async def test_oversized_tool_results_stay_out_of_the_prompt():
    @jl.tool(effect="read_only")
    def fetch_page(url: str) -> str:
        return "lorem ipsum " * 5_000

    async def agent(run):
        page = await run.call(fetch_page, url="https://example.com")
        with pytest.raises(jl.OversizedInput):
            await run.llm(opus_mock(), [jl.user(page)])
        # Trimming it explicitly is fine.
        await run.llm(opus_mock(), [jl.user(run.reveal(page)[:2_000])])
        return "ok"

    result = await jl.start(agent, budget=jl.Budget(max_tool_result_tokens=2_000), journal=jl.journal.memory())
    assert result.value == "ok", result.error


async def test_per_call_context_limit():
    async def agent(run):
        with pytest.raises(jl.ContextTooLarge):
            await run.llm(opus_mock(), [jl.user("x" * 50_000)])
        return "ok"

    result = await jl.start(agent, budget=jl.Budget(context_tokens=20_000), journal=jl.journal.memory())
    assert result.value == "ok", result.error


async def test_unknown_model_with_a_money_budget():
    model = jl.mock.model(["hi"], price_as="acme-large")

    async def agent(run):
        await run.llm(model, [jl.user("hi")])

    result = await jl.start(agent, budget=jl.Budget(usd=1.00), journal=jl.journal.memory())
    assert isinstance(result.error, jl.NoPrice)

    model = jl.mock.model(["hi"], price_as="acme-large")
    result = await jl.start(
        agent,
        budget=jl.Budget(usd=1.00),
        journal=jl.journal.memory(),
        prices={"acme-large": {"input": 1.0, "output": 2.0}},
    )
    assert result.status == "completed", result.error
    assert result.spent["usd"] > 0


async def test_journal_records_bounds_and_actual_costs(tmp_path):
    db = tmp_path / "runs.db"

    async def agent(run):
        await run.llm(opus_mock(), [jl.user("hi")])

    await jl.start(agent, budget=jl.Budget(usd=1.00), journal=db, run_id="r")
    entries = jl.journal.entries("r", journal=db)
    intent = next(e for e in entries if e["kind"] == "intent" and e["effect_kind"] == "llm")
    result = next(e for e in entries if e["kind"] == "result" and e["effect_id"] == intent["effect_id"])
    assert intent["cost_bound"]["usd_micros"] >= result["cost"]["usd_micros"] == 80_160
    assert not result["overshoot"]
    assert entries[0]["budget"]["limits"]["usd_micros"] == 1_000_000
    assert entries[0]["price_table"].startswith("anthropic-")
    assert entries[-1]["spent"]["usd_micros"] == 80_160


async def test_no_test_in_this_file_overshoots(tmp_path):
    """Every reservation in a realistic run covers its actual cost."""
    db = tmp_path / "runs.db"
    await jl.start(runaway_agent, budget=jl.Budget(usd=1.00), journal=db, run_id="r")
    results = [e for e in jl.journal.entries("r", journal=db) if e["kind"] == "result"]
    assert results and not any(e["overshoot"] for e in results)
