# Prompt playground over recorded runs

Jackline's prompt playground re-runs an agent from a recorded run's input args
with edited prompt text, a new system prompt and/or a different model adapter.
The new run keeps the original policy, grants and input, gets a hard budget, is
recorded in a journal, and can be compared with the original and saved as a
regression case for `jackline eval`.

## Command line

```bash
jackline --journal runs.db playground SUPPORT-1042 \
  --agent myapp.agents:support \
  --system "You are a concise support agent." \
  --prompt "Where is my order?" \
  --model myapp.models:cheap \
  --budget-usd 0.20 \
  --out-journal playground.db \
  --save-case tests/eval/cases.json
```

- `--prompt` replaces the first user message for the first LLM call; later
  messages in a multi-step agent are unchanged.
- `--system` replaces the first dialled system prompt.
- `--model module:attribute` loads a `jl.Model` instance or zero-argument
  factory and uses it for every LLM call in the new run. Without `--model`, the
  agent runs its original model.
- `--budget-usd` sets the money cap; the default is a hard $1 / 2 minute / 20
  step budget.
- `--out-journal` persists the new run so it can be replayed or evaluated;
  required with `--save-case`.
- `--save-case` appends a case (status + tool names) to a JSON/JSONL eval
  dataset for regression runs with `jackline eval`.

The text output compares the old/new status, output and spend; `--json` emits
the full report including old/new summaries, LLM call counts and change flags.

## Python API

```python
report = await jl.playground.run_async(
    agent,
    "SUPPORT-1042",
    journal="runs.db",
    prompt="Where is my order?",
    system="You are a concise support agent.",
    model=cheap_model,
    out_journal="playground.db",
)
jl.playground.save_case("tests/eval/cases.json", report)
```

`jl.playground.run(...)` is the synchronous wrapper for CLI/scripts. The report
matches the CLI JSON and includes `old`/`new` run summaries.

**Budget note.** Treat a real-model playground run as production spend: the
playground enforces a hard budget before every LLM call, but use a cheap model
or a mock for iteration and raise the cap deliberately. Use `jl.mock.model` or a
fake provider for offline experiments.
