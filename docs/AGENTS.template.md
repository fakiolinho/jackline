# Agent instructions: this project uses Jackline

Copy this file into your project as `AGENTS.md` (or `CLAUDE.md`) so coding agents follow Jackline's rules. The full reference is [llms.txt](https://fakiolinho.github.io/jackline/llms.txt).

## When writing or editing agent code

- Agent functions look like `async def name(run: jl.Run, ...)`. Everything that touches the outside world goes through `run`: `run.llm`, `run.call`, `run.agent`, `run.gather`, `run.now()`, `run.random()`, `run.uuid()`.
- Never call `time.time()`, `datetime.now()`, `random`, `uuid4()`, `asyncio.gather`, HTTP libraries or a model SDK directly inside an agent function. Wrap outside calls in a `@jl.tool`.
- Every new tool declares `effect=` (`read_only`, `idempotent` or `irreversible`) and, if it returns data from our own systems, `output=jl.trusted()`. Irreversible tools that move money or send messages take `ctx: jl.EffectContext`, pass `ctx.idempotency_key` to the provider, and get a `reconcile=` function.
- Results are handles. Pass them along unrevealed; call `run.reveal()` only when code must branch on a value, and never branch on untrusted text to decide a consequential action.
- Don't loosen `jl.Policy` rules, widen capabilities, or add `run.endorse`/`run.declassify` without saying why in the change description.
- Agent arguments must be plain data.

## Before finishing a change

```bash
jackline check src/
```

```bash
jackline --journal tests/fixtures/runs.db verify myapp.agents:main
```

The first finds non-deterministic or unmediated calls. The second replays recorded runs offline. If it reports a divergence, either the change is wrong or the recording needs updating; say which.
