"""M1 demo: record an agent run, replay it offline, catch a changed call.

Runs without an API key: the model is a scripted mock, which Jackline checks
and journals exactly like a real one.

    python examples/m1_replay_demo.py
"""

import asyncio
import os
import tempfile

import jackline as jl

TOOL_CALLS = 0


@jl.tool(effect="read_only")
async def lookup_order(order_id: str) -> dict:
    global TOOL_CALLS
    TOOL_CALLS += 1
    return {"id": order_id, "total": 42.50, "status": "delivered"}


@jl.tool(effect="irreversible")
async def send_reply(ticket_id: str, body: str, ctx: jl.EffectContext) -> str:
    global TOOL_CALLS
    TOOL_CALLS += 1
    return f"sent (idempotency key {ctx.idempotency_key[:8]}…)"


def scripted_model():
    return jl.mock.model(["Your order 1042 was delivered; total $42.50."], name="support")


async def support_agent(run: jl.Run, ticket_id: str, order_id: str, model=None) -> str:
    model = model or scripted_model()
    order = await run.call(lookup_order, order_id=order_id)
    reply = await run.llm(model, [jl.system("Answer the customer in one sentence."), jl.user(order)])
    receipt = await run.call(send_reply, ticket_id=ticket_id, body=reply.text)
    return run.reveal(receipt)


class NoNetworkModel(jl.Model):
    """Stands in for the model during replay and fails if it is ever called."""

    target = "mock:support"

    async def execute(self, request):
        raise AssertionError("replay called the model")


async def main() -> None:
    global TOOL_CALLS
    db = os.path.join(tempfile.mkdtemp(), "runs.db")

    print("1. Recording a live run")
    live = await jl.start(support_agent, "T-77", "1042", run_id="ticket-T-77", journal=db)
    print(f"   result: {live.value}")
    print(f"   tool calls made: {TOOL_CALLS}")
    for e in jl.journal.entries("ticket-T-77", journal=db):
        detail = e.get("target") or e.get("status") or e["kind"]
        print(f"   #{e['seq']:<2} {e['kind']:<12} {detail:<14} {e['hash'][:12]}…")

    print("\n2. Replaying offline")
    TOOL_CALLS = 0

    async def replay_agent(run, ticket_id, order_id):
        return await support_agent(run, ticket_id, order_id, model=NoNetworkModel())

    replayed = await jl.replay(replay_agent, "ticket-T-77", journal=db)
    print(f"   result: {replayed.value}")
    print(f"   tool calls made: {TOOL_CALLS}, model calls made: 0")
    assert replayed.value == live.value and TOOL_CALLS == 0

    print("\n3. Replaying after someone changed the agent")

    async def changed_agent(run, ticket_id, order_id):
        await run.call(lookup_order, order_id="9917")  # a different order than recorded
        return "?"

    try:
        await jl.replay(changed_agent, "ticket-T-77", journal=db)
    except jl.Divergence as exc:
        print(f"   Divergence: {exc}")


if __name__ == "__main__":
    asyncio.run(main())
