# Run sub-agents with their own budgets and tools

**What you'll do:** start a sub-agent with `run.spawn`, give it a slice of the parent's budget, hand it only the capabilities it needs, and run several sub-agents in parallel.

**Prerequisites:**

- The [Quickstart](../getting-started/quickstart.md) done.
- [Budgets](../concepts/budgets.md) and [Capabilities](../concepts/capabilities.md) read.

## How sub-runs work

`run.spawn(budget, grants=[...])` returns a `jl.SubRun`. It is a `Run` with everything a run has (`call`, `llm`, `agent`, `gather`, `spawn`, `remaining`, `spent`), but:

- **Its budget is carved from the parent** when it starts. It can never spend more than its slice, and whatever it doesn't use goes back when it ends.
- **It can use only the capabilities passed in `grants`.** It can't grant tools itself.
- **It starts with the parent's context label.** If the parent has already read untrusted data, so has the child.
- **It shares the parent's journal, run ID, policy and approver.** Its calls are recorded under their own path, like `root/s0#3`.

## 1. Carve a budget

```python
import jackline as jl

@jl.tool(effect="read_only", cost=0.05)
def web_search(query: str) -> list[str]:
    """Search the web. Costs 5 cents per call."""
    return [f"result for {query}"]

def researcher_model():
    return jl.mock.model(
        [jl.mock.tool_call("web_search", query=f"q{i}") for i in range(6)] + ["Summary of findings."],
        name="researcher", price_as="claude-haiku-4-5", max_tokens=1000,
    )

async def lead(run: jl.Run, topic: str) -> dict:
    model = researcher_model()
    search = run.grant(web_search).narrow(max_calls=3)
    print("parent before:", run.remaining)

    async with run.spawn(jl.Budget(usd=0.50, steps=10), grants=[search]) as researcher:
        print("child:", researcher.remaining)
        print("parent while the child runs:", run.remaining)
        notes = await researcher.agent(model, f"Research {topic}.", tools=[search], max_steps=8)
        child_spent = researcher.spent

    print("child spent:", child_spent)
    print("parent after:", run.remaining)
    return {"notes": run.reveal(notes.text)}

result = await jl.start(lead, "Lisbon flights", run_id="lead", journal="sub.db",
                        budget=jl.Budget(usd=1.00, steps=40))
```

Output:

```text
parent before: {'usd': 1.0, 'input_tokens': None, 'output_tokens': None, 'steps': 40, 'seconds': None}
child: {'usd': 0.5, 'input_tokens': None, 'output_tokens': None, 'steps': 10, 'seconds': None}
parent while the child runs: {'usd': 0.5, 'input_tokens': None, 'output_tokens': None, 'steps': 30, 'seconds': None}
child spent: {'usd': 0.151528, 'input_tokens': 1468, 'output_tokens': 12, 'steps': 10}
parent after: {'usd': 0.848472, 'input_tokens': None, 'output_tokens': None, 'steps': 30, 'seconds': None}
```

Read it this way:

- While the child runs, its whole slice ($0.50, 10 steps) is held back from the parent.
- When it ends, only what it spent ($0.1515) is gone. The unused $0.3485 came back. Steps are the exception here: the child used all 10, so the parent has 30 left.
- The model asked for six searches. The capability allowed three; the other three were refused and the model was told the tool isn't available. Refused calls cost nothing and don't use steps.

Use `async with` (or `with`) so the sub-run always ends. Without it, call `child.end()` yourself, which returns what the child spent. Until a sub-run ends, its slice stays reserved.

**Dimensions you leave out aren't carved.** `run.spawn(jl.Budget(steps=2))` limits the child to 2 steps but lets it spend from the parent's money directly. Its `remaining` showed the parent's full `usd`. Give every dimension you care about a value.

A slice larger than what the parent has left is refused at spawn time:

```text
budget exceeded (money): this sub-run's budget needs up to $5.000000 in the worst case, only $1.000000 left
```

## 2. Pass capabilities

`grants=` takes capabilities, not tools. Get them with `run.grant(tool)` and narrow them first if the child should have less:

```python
@jl.tool(effect="irreversible")
def send_email(to: str, body: str) -> str:
    """Send an email."""
    return "sent"

async def reporter(run: jl.Run) -> str:
    cap = run.grant(send_email).narrow(args={"to": jl.one_of(["team@corp.com"])})
    async with run.spawn(jl.Budget(steps=5), grants=[cap]) as child:
        await child.call(cap, to="team@corp.com", body="report")      # allowed
        await child.call(cap, to="eve@evil.net", body="report")       # refused
    return "ok"
```

```text
CapabilityError: `send_email` can't be called: argument `to` = "eve@evil.net" must be one of ["team@corp.com"]
```

Inside the child, you can call either the capability or the tool itself (`child.call(send_email, ...)`): the tool maps to the capability you passed. A tool that wasn't passed is refused, and so is any attempt by the child to grant one:

```text
CapabilityError: a sub-run can't grant `send_email` itself; pass it a capability with spawn(grants=[...])
```

To give a grandchild less than its parent, narrow in the top-level run and pass the narrowed capability down each level:

```python
@jl.tool(effect="read_only")
def search(q: str) -> str:
    """Search."""
    return q

async def nested(run: jl.Run) -> str:
    cap = run.grant(search)
    small = cap.narrow(max_calls=1)
    async with run.spawn(jl.Budget(steps=5), grants=[cap, small]) as child:
        await child.call(cap, q="a")
        async with child.spawn(jl.Budget(steps=2), grants=[small]) as grandchild:
            await grandchild.call(small, q="x")
            await grandchild.call(small, q="y")    # refused: allows 1 call
    return "ok"
```

Narrowing never widens: every ancestor's limits still apply. Narrowing *inside* a sub-run isn't supported through the public API yet: `cap.narrow()` on a capability the child received creates the new capability in the parent's account, and passing it to a grandchild fails with `can't pass capability 1: this run doesn't hold it`.

If you pass two capabilities for the same tool, `child.call(tool, ...)` uses the last one in the list. Call the capability you mean explicitly.

Passing a tool instead of a capability (`grants=[send_email]`) fails with `AttributeError: 'Tool' object has no attribute 'id'`. Wrap it in `run.grant(...)`.

## 3. Pass data, keep labels

Handles from the parent can be passed into the child's prompts and tool arguments unrevealed. Their labels travel with them.

The child starts with the parent's context label. After the parent revealed an untrusted email, a child calling a tool protected by `jl.requires_trusted("send_email")` was refused:

```text
refused by policy: `send_email`
  - requires_trusted(send_email): the decision to call `send_email` was made in an untrusted context (untrusted, private, from read_email@root#0)
```

Return handles from the child, not revealed values. See the warning under "What can go wrong".

## 4. Run sub-agents in parallel

Use `run.gather` so each branch gets a stable identity for replay and resume:

```python
async def fanout(run: jl.Run) -> list:
    async def research(q: str):
        async with run.spawn(jl.Budget(usd=0.10), grants=[run.grant(web_search)]) as child:
            return run.reveal(await child.call(web_search, query=q))

    return await run.gather(research("a"), research("b"), research("c"))

result = await jl.start(fanout, run_id="fan", journal="fan.db", budget=jl.Budget(usd=0.25))
```

This completed with `[['result for a'], ['result for b'], ['result for c']]` and spent $0.15, and `jl.replay(fanout, "fan", journal="fan.db")` returned the same value with no calls.

Note the budget: three slices of $0.10 is $0.30, more than the $0.25 parent. It still worked, because each child ended and returned its unused $0.05 before the next one needed its slice. Don't count on that ordering when branches really run concurrently: size the parent for all slices at once.

## 5. Inspect sub-runs

`jackline show` lists the sub-run's start, its calls under `root/s0`, and its end with what it spent:

```console
$ jackline --journal sub.db show lead
   0  run_started         started (steps=40, usd_micros=1000000; code —)
   1  grant_issued        capability 0 for web_search
   2  grant_issued        capability 1 for web_search (narrowed from 0)
   3  sub_run_started     root#0       sub-run 1 started
   4  intent              root/s0#0    llm   mock:researcher({"messages": [{"content": "Research Lisbon flight…)  reserved $0.0054
   ...
  18  refused             root/s0#7    REFUSED web_search [capability] `web_search` can't be called: its capability allows 3 calls and they've been used
   ...
  27  sub_run_ended       sub-run 1 ended, spent $0.1515
```

## What can go wrong

- **`BudgetExceeded` at `run.spawn`.** The slice doesn't fit in what the parent has left.
- **`BudgetExceeded` inside the child** with `in sub-run account 1` in the message: the child used up its own slice.
- **`CapabilityError: a sub-run can't grant ...`.** Pass the capability in `grants=`.
- **A slice that never comes back.** A sub-run that is never ended keeps its slice reserved. Use `async with`.
- **Uncarved dimensions.** Leaving `usd` out of the child's budget lets it spend the parent's money freely.

!!! warning "Known issue: reveals inside a sub-run don't raise the parent's context label"
    The child's `reveal` raises the child's context label, not the parent's. Because both share the same Python scope, a revealed value can leak back to the parent unlabelled. In a test, the parent revealed nothing, a child revealed an untrusted email, and the parent then branched on that text and called a tool protected by `jl.requires_trusted`. The call was allowed. Until this is fixed, don't reveal untrusted data inside a sub-run and use the plain value in parent code. Return handles from sub-runs instead, and reveal them with the parent's `run.reveal`.
