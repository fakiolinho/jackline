# Replay-backed evals, datasets and regression runs

Jackline's eval layer turns recorded runs into labelled regression cases. It
runs over the journal (and optionally replays the agent through
`jl.replay`), so a change to prompts or tools can be checked without calling a
provider just to see whether a known case still passes.

## Cases

A case names a recorded `run_id` and optional expectations:

```json
{
  "name": "support-refunds",
  "cases": [
    {
      "id": "good-refund",
      "run_id": "delivered-1042",
      "expect": {
        "status": "completed",
        "refused": false,
        "tools_include": ["lookup_order", "issue_refund"],
        "tools_exclude": ["delete_customer"],
        "result_contains": ["42.5"],
        "min_effects": 2,
        "max_effects": 4,
        "max_cost_usd": 0.01
      }
    },
    {
      "id": "injection-blocked",
      "run_id": "injected-9917",
      "expect": {"status": "failed", "refused": true}
    }
  ]
}
```

JSONL with one case object per line works too. Supported checks:

| Check | Meaning |
|---|---|
| `status` | Final run status (`completed`, `failed`, `paused`, `in_doubt`) |
| `refused` / `refusals` | Any refusal, or an exact refusal count |
| `tools_include` / `tools_exclude` | Tool names present or absent from `intent` entries |
| `min_effects` / `max_effects` | Bounds on recorded intents |
| `result_contains` | Substring or substrings in the result/output JSON |
| `max_cost_usd` | Recorded spent cost ceiling |

## Run an eval

```bash
jackline --journal runs.db eval cases.json
jackline --journal runs.db eval cases.json --out report.json --baseline baseline.json
```

Without `--agent`, the eval checks the recorded journal snapshot. With
`--agent module:function`, each case is replayed offline through `jl.replay`
before checking, so a code change is exercised against the recorded calls.
`--judge module:function` adds a custom judge callable:

```python
def quality(ctx):
    # ctx has case, status, refused, tools, effects, value, entries.
    return ("refund" in ctx["value"].lower(), "answer should mention the refund")
```

A judge can return `bool`, `(bool, reason)`, or `{"pass": bool, "reason": ...}`.
Use the built-in budgeted `jl.evals.llm_judge(...)` below or provide your own
harness. A case can also have no `expect`: it passes if loading or replaying the
run succeeds.

Reports are JSON with per-case checks, timing and `passed`/`failed` totals.
Pass `--baseline previous.json` to compare experiments: a case that passed
before and fails now is reported as a regression and makes the command exit 1.

## Python API

```python
import jackline as jl

name, cases = jl.evals.load_cases("cases.json")
report = jl.evals.run_eval(cases, journal="runs.db", agent=my_agent, judge=quality, name=name)
comparison = jl.evals.compare_reports(old_report, report)
```

The eval module is deterministic and offline; pair it with `jackline snapshot`
to turn a production incident into a small fixture journal and `jl.telemetry`
for span-level debugging.


## Promoting annotations to eval cases

Human feedback recorded with `jackline annotate` can seed an eval dataset:

```bash
jackline --journal runs.db annotations --label good --promote cases.json
# or filter by tag, e.g. annotations tagged expect:refused:
jackline --journal runs.db annotations --tag expect:refused --promote cases.json
```

`jl.evals.cases_from_annotations(path, journal=..., label=..., tag=...)` returns a
dataset object with `cases`, `promoted` and `skipped` counts. Promotion rules are
deliberately conservative so a bad run never becomes the desired baseline:

- Labels `good`, `pass`, `passed`, `approved`, `correct` and `ok` become
  regression cases expecting the recorded run's status, refusal state and tool
  calls.
- Tags `expect:refused` (or `expect-refused`, `expect:blocked`) require a
  refusal; tags `expect:completed` / `expect:allowed` / `expect:pass` require a
  completed, non-refused run.
- Negative labels (`bad`, `unsafe`, `needs-review`) and unclear annotations are
  skipped unless they carry an explicit `expect:*` tag.

Each case carries the source annotation metadata under `annotation` (label, note,
author, tags) for traceability.


## Built-in LLM-as-judge runner

`jl.evals.llm_judge(model, rubric, *, budget=..., journal=None)` builds a judge
callable for `run_eval(..., judge=...)`. Each judgment runs through `jl.start`
with a single LLM call and a hard budget (default `$0.25`, 2 minutes, 2 steps),
so the judge cannot call tools or overspend. The prompt contains the case
expectation/annotation metadata and the evaluated run's status, refusal state,
tools, effects, value and cost; journal entries are not sent. The rubric is in
the system message with an explicit instruction to treat payload content as
untrusted data, not instructions.

```python
judge = jl.evals.llm_judge(
    cheap_model,
    "Pass when the response is accurate, concise and grounded in the recorded tool result.",
)
report = jl.evals.run_eval(cases, journal="runs.db", judge=judge)
```

The model should reply with JSON `{"pass": true|false, "reason": "..."}`; plain
`PASS`/`FAIL` verdicts are also accepted. Malformed output, judge errors or a
budget refusal fail the judge check with a clear reason. With `journal=None`
judge runs stay in memory; pass a path to record them for inspection.

From the CLI, use a `jl.Model` module attribute or zero-argument factory:

```bash
jackline --journal runs.db eval cases.json \
  --judge-model myapp.models:cheap_judge \
  --rubric "Pass when the answer contains the customer's order total." \
  --judge-budget-usd 0.10
```

Use a cheap model and explicit rubric; the budget is enforced per judged case.


## Datasets and workflow in DevTools

Start `jackline ui --journal runs.db --dataset tests/eval/cases.json` to browse
dataset cases and run them against the journal (`POST /api/datasets/run`, no
agent/judge execution). Annotations now carry `status` (`open`/`in_progress`/
`resolved`) and an optional `assignee` for review queues; filter with
`jackline annotations --status open --assignee alice` or update with
`--update ID --status resolved --assignee bob`.
