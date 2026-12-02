"""An agent for the CLI tests."""

import time

import jackline as jl

COUNT = {"n": 0}


@jl.tool(effect="read_only")
def lookup(order_id: str) -> dict:
    COUNT["n"] += 1
    return {"id": order_id, "total": 42.5}


@jl.tool(effect="irreversible")
def refund(order_id: str, amount: float) -> str:
    return "ok"


async def agent(run: jl.Run, order_id: str):
    order = await run.call(lookup, order_id=order_id)
    return run.reveal(order)


async def changed_agent(run: jl.Run, order_id: str):
    order = await run.call(lookup, order_id="different")
    return run.reveal(order)


async def sloppy_agent(run: jl.Run):
    started = time.time()  # not recorded: breaks replay
    return started
