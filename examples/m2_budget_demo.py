"""M2 demo: a runaway agent loop stopped by a hard budget.

Runs without an API key: the model is a scripted mock that costs money like
Claude Opus 5.5 ($4 / $20 per million tokens), using Jackline's price table.

    python examples/m2_budget_demo.py
"""

import asyncio
import os
import tempfile

import jackline as jl


def opus_like():
    # Every call uses its full 4,000 output tokens, like a model stuck in a loop.
    reply = {"text": "Let me check that again…", "usage": {"input_tokens": 1_200, "output_tokens": 4_000}}
    return jl.mock.model([reply] * 1_000, name="opus", price_as="claude-opus-5-5", max_tokens=4_000)


@jl.tool(effect="read_only", cost=0.02)
async def paid_search(query: str) -> list[str]:
    """A search API that costs 2 cents per call."""
    return [f"result for {query}"]


async def stuck_agent(run: jl.Run) -> dict:
    model = opus_like()
    history = [jl.user("Find the cheapest flight to Lisbon. " * 30)]
    calls = 0

    # A research sub-agent gets a fixed slice; whatever it doesn't use comes back.
    async with run.spawn(jl.Budget(usd=0.25, steps=10), grants=[run.grant(paid_search)]) as research:
        for q in ["flights", "airports", "baggage", "visas", "weather", "hotels"]:
            try:
                await research.call(paid_search, query=q)
            except jl.BudgetExceeded:
                break
        research_spent = research.spent["usd"]

    # The main loop never decides it's done.
    try:
        while True:
            reply = await run.llm(model, history)
            history.append(jl.assistant(reply.text))
            history.append(jl.user("Are you sure? Check again."))
            calls += 1
    except jl.BudgetExceeded as stop:
        return {"model_calls": calls, "research_spent": research_spent, "stopped_because": stop.message}


async def main() -> None:
    db = os.path.join(tempfile.mkdtemp(), "runs.db")
    budget = jl.Budget(usd=2.00, minutes=5)

    print(f"Budget: ${budget.usd:.2f}, {budget.minutes} minutes\n")
    result = await jl.start(stuck_agent, run_id="lisbon", journal=db, budget=budget)
    v = result.value
    print(f"Model calls before the budget stopped the loop: {v['model_calls']}")
    print(f"Research sub-agent spent: ${v['research_spent']:.2f} of its $0.25 slice")
    print(f"Stopped because: {v['stopped_because']}")
    print(f"\nTotal spent: ${result.spent['usd']:.4f} of ${budget.usd:.2f}  (never more)")
    print(
        f"Tokens: {result.spent['input_tokens']:,} in, {result.spent['output_tokens']:,} out; steps: {result.spent['steps']}"
    )

    entries = jl.journal.entries("lisbon", journal=db)
    over = [e for e in entries if e["kind"] == "result" and e["overshoot"]]
    refused = [e for e in entries if e["kind"] == "refused"]
    print(f"\nJournal: {len(entries)} entries, {len(refused)} refusals recorded, {len(over)} overshoots")

    replayed = await jl.replay(stuck_agent, "lisbon", journal=db)
    print(f"Replay: same result = {replayed.value == v}, refused at the same call, no model or tool calls")


if __name__ == "__main__":
    asyncio.run(main())
