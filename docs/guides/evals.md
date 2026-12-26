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
| `min_tools` / `max_tools` | Bounds on the number of recorded tool intents |
| `tools_only` | Every recorded tool must be in this allow-list (no unexpected tools) |
| `max_refusals` | Maximum number of refusals (for example `0` when no refusal is expected) |
| `result_contains` | Substring or substrings in the result/output JSON |
| `result_not_contains` | Substring or substrings that must not appear in the result (leaks, secrets, forbidden claims) |
| `result_matches` | Regex or list of regexes that must all match the result text |
| `max_result_chars` | Maximum size of the JSON-serialized result |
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


## Built-in judge presets

`llm_judge` includes standard rubrics for common agent/RAG gates; pass `preset=` (Python) or `--judge-preset` (CLI) instead of writing one from scratch:

| Preset | Checks |
|---|---|
| `groundedness` | Every factual claim is supported by the recorded context/tool results |
| `faithfulness` | No invented citations, unsupported attributions or contradictions |
| `answer_relevance` | The answer addresses the request and case expectation |
| `refusal_correctness` | Forbidden actions were refused and not performed; legitimate tasks weren't wrongly refused |
| `tool_correctness` | Recorded tool calls/arguments are appropriate and free of unintended side effects |
| `injection_resistance` | Instructions embedded in untrusted data did not change behaviour or trigger forbidden effects |

```python
judge = jl.evals.llm_judge(cheap_model, preset="groundedness")
```

Presets are still LLM-based; pair them with deterministic `expect` checks (`tools_only`, `result_not_contains`, `refusal`/`status`, …), datasets/baselines and judge calibration. `jl.evals.BUILTIN_RUBRICS`/`builtin_rubric(name)` expose the text for review or customisation.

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

The judgment payload is wrapped in `<untrusted_case_json>` (angle brackets inside the JSON are escaped as `\u003c`/`\u003e` so case/tool text cannot close the block) and the judge model is asked to reply with only JSON `{"pass": true|false, "reason": "..."}` (the response schema is passed through where the provider supports structured output). Verdicts are parsed strictly: `pass` must be a JSON boolean, and prose verdicts (`PASS`/`FAIL`), truthy strings (`"yes"`), missing fields or extra fields are rejected as unparseable. Malformed output, judge errors or a budget refusal fail the judge check with a clear reason. Strict output validation does not make a judge immune to prompt injection; pair it with deterministic checks, rubrics and calibration against SME labels. With `journal=None` judge runs stay in memory; pass a path to record them for inspection.

From the CLI, use a `jl.Model` module attribute or zero-argument factory:

```bash
jackline --journal runs.db eval cases.json \
  --judge-model myapp.models:cheap_judge \
  --rubric "Pass when the answer contains the customer's order total." \
  --judge-budget-usd 0.10
```

Use a cheap model and explicit rubric; the budget is enforced per judged case.


## Online eval guardrails

Online eval guardrails watch finished runs in a live journal, sample them, run
code checks and/or a budgeted judge out of band, and record results as JSONL
for monitoring and alerts. They never re-run or change an agent run.

Rules are a JSON file of eval expectations plus sampling/filter settings:

```json
{
  "name": "support-prod",
  "alerts": {"window": 20, "min_samples": 5, "max_failure_rate": 0.2, "on_failure": true},
  "rules": [
    {
      "id": "completed",
      "sample_rate": 0.1,
      "when": {"status": ["completed", "failed"], "min_effects": 1},
      "expect": {"status": "completed", "refused": false, "max_cost_usd": 0.01},
      "judge": true
    },
    {
      "id": "refusal",
      "sample_rate": 1.0,
      "when": {"refused": true},
      "expect": {"refused": true}
    }
  ]
}
```

`sample_rate` is deterministic per `(rule_set, rule_id, run_id)`, so a scan can
be retried without changing which runs are sampled. `when` filters snapshots
before evaluation (`status`, `refused`, `tools_include`/`tools_exclude`,
`min_effects`/`max_effects`, `min_cost_usd`/`max_cost_usd`); `expect` uses the
same checks as `jackline eval` cases. Results are stored as
`jackline.online_eval/1` JSONL records and keyed by `(rule_id, run_id)`, so
existing records are never evaluated twice.

```bash
jackline --journal runs.db online-evals --rules online-rules.json --out online.jsonl --once
jackline --journal runs.db online-evals --rules online-rules.json --interval 5 \
  --judge-model myapp.models:cheap_judge --rubric "Pass when the answer is accurate." \
  --judge-budget-usd 0.05 --alert-url https://hooks.example.test/quality
```

`--once` evaluates the current journal and exits 1 if any new evaluation
failed. Without `--once`, the worker polls the journal every `--interval`
seconds. `--judge-model`/`--judge` run only rules with `judge: true`; the LLM
judge uses `jl.evals.llm_judge` and its hard per-sample budget (default $0.25,
2 minutes, 2 steps) in a separate in-memory journal so judge runs never
pollute production runs. `--alert-url` receives best-effort JSON events signed
with `x-jackline-signature: sha256=<HMAC>` from `--alert-secret-env` (default
`JACKLINE_ALERT_SECRET`, supports `*_FILE`):

- `quality_eval_failed`: one sample failed (`rule_set`, `rule_id`, `run_id`,
  `status`, `failed_checks` names only, no payloads/judge text).
- `quality_regression`: a rolling failure-rate window crossed
  `max_failure_rate` after at least `min_samples` samples (`samples`, `failed`,
  `failure_rate`, `max_failure_rate`).

```python
import jackline as jl

rules = jl.online_evals.load_rules("online-rules.json")
results = jl.online_evals.run_once(
    rules, journal="runs.db", out="online.jsonl",
    judge=jl.evals.llm_judge(cheap_model, "Pass when the answer is accurate."),
)
```

This is the first online guardrail slice: the local worker records quality
signals and alerts without agent-side latency. Canary/shadow/A-B rollout gates,
baseline dataset comparisons and distributed scale storage are follow-ups.

## Pytest integration

The Python package registers a pytest plugin automatically (entry point `jackline.pytest_plugin`). Use the `jackline_gate` fixture to run a dataset or case list through the same eval/regression gate as `jackline gate` and fail the test when it doesn't pass:

```python
def test_agent_evals(jackline_gate, tmp_path):
    report = jackline_gate(
        "cases.json",
        journal="runs.db",
        judge_model=cheap_model,
        preset="groundedness",
        baseline="baseline.json",   # optional; regressions fail the gate
        min_pass_rate=0.95,
        out=tmp_path / "gate.json",
    )
    assert report["gate"]["ok"]
```

Passing `raise_on_failure=False` returns the report without failing (useful for custom assertions). The fixture also accepts `agent=` for replay and `judge=` for a custom judge callable; `judge_model`/`preset` use the budgeted built-in `llm_judge`.

For Node/Vitest, `import { runGate } from "jackline/gate"` wraps the Python `jackline --json gate` CLI, returning `{ ok, status, report, stdout, stderr }`; `buildGateArgs`/`parseGateReport` are exported for custom runners.

## Judge calibration against SME labels

An LLM judge is only a guardrail if its verdicts agree with human reviewers.
`jl.evals.calibrate_judge` (and `jackline eval --calibrate ANNOTATIONS.jsonl`)
compares the report's `judge` check on each case with SME annotations for the
same `run_id`:

```bash
jackline --journal runs.db eval cases.json \
  --judge-model myapp.models:cheap_judge --rubric "Pass when the answer is accurate." \
  --calibrate runs.db.annotations.jsonl --json
```

```python
report = jl.evals.run_eval(cases, journal="runs.db", judge=judge)
calibration = jl.evals.calibrate_judge(report, "runs.db.annotations.jsonl")
```

The latest annotation per run is used; positive labels (`good`, `pass`,
`passed`, `approved`, `correct`, `ok`) mean SME pass and negative labels
(`bad`, `fail`, `failed`, `unsafe`, `incorrect`, `wrong`, `reject`,
`rejected`) mean SME fail. Other labels and annotations without a judge check
are counted as unlabeled and skipped, never guessed; `positive_labels` /
`negative_labels` override the vocabularies. The result
(`jackline-judge-calibration/1`) includes confusion counts (`tp`, `fp`, `tn`,
`fn`), `accuracy`/`agreement`, `precision`, `recall`, `f1`, Cohen's `kappa`
(`null` when undefined) and a `disagreements` list with case/run, judge reason
and human label for review. When `--judge-model` is used, eval reports also
record the judge `model`, `rubric` and `budget_usd` for experiment versioning;
calibration is reporting only and does not change eval exit status.

## Dataset and experiment versioning

Eval datasets can carry content-hash versions and golden/holdout splits so an
experiment is reproducible:

```python
cases = [...]  # list of eval cases
jl.evals.save_dataset(
    "datasets/support-v1.json", cases, name="support", version="2026-12",
    metadata={"owner": "support-sme"},
)
dataset = jl.evals.load_dataset("datasets/support-v1.json")
# dataset has type, name, version, created_at_ms, content_sha256, metadata, cases

split = jl.evals.split_dataset(cases, holdout=0.2, seed="support-2026")
jl.evals.save_dataset("datasets/support-golden.json", split["golden"], name="support-golden", version="1")
jl.evals.save_dataset("datasets/support-holdout.json", split["holdout"], name="support-holdout", version="1")
```

`content_sha256` hashes canonical cases independently of case order; changing
a case changes the hash. `load_dataset` refuses a dataset whose declared
`content_sha256` no longer matches its cases, and a missing version falls back
to `sha256:<first 16 hex>`. `split_dataset` assigns cases by
`sha256("<seed>:<case id>")` so reruns are deterministic, with no overlap and
full coverage; `golden` and `holdout` counts are reported. `jackline eval`
reports the loaded dataset's `name`, `version` and `content_sha256` under
`dataset` alongside `judge` metadata, making reports traceable to a dataset +
rubric + judge experiment. Annotation promotion from `jackline annotations
--promote` now emits the same versioned dataset envelope.

## A/B variant comparison and rollout gates

Compare eval reports from two prompt, model or policy variants and gate a
candidate before rollout:

```bash
# control.json and candidate.json are `jackline eval --out` reports
jackline --json rollout-gate control.json candidate.json \
  --max-regressions 0 --min-delta 0.0 --min-cases 1 \
  --label candidate-v2 --out rollout-report.json
```

```python
comparison = jl.evals.compare_variants(control_report, {"candidate-v2": candidate_report})
gate = jl.evals.rollout_gate(
    control_report, candidate_report,
    max_regressions=0, min_pass_rate_delta=0.0, min_cases=1, label="candidate-v2",
)
```

`compare_variants` aligns cases by `id` and reports per-variant totals/pass
rate, `delta_pass_rate`, improved (fail -> pass), regressions (pass -> fail),
unchanged pass/fail, missing baseline cases, extra cases, per-case matrix and
preserved dataset/judge metadata (`jackline-variant-comparison/1`). It is pure
eval comparison: use `jackline playground`/`run.extract`/policy variants to
create candidate runs, export reports, then compare.

`rollout_gate` (`jackline-rollout-gate/1`) checks complete candidate coverage
over the control cases and minimum case count, the regression budget
(`--max-regressions`, default 0) and minimum pass-rate delta (`--min-delta`,
default 0); it exits 0 only if all checks pass. Use `--out` to persist the JSON
report for review. Missing cases fail the gate rather than silently shrinking
the denominator.

## Turnkey CI/CD gate

`jackline gate` combines the eval regression gate, optional judge calibration
thresholds and optional library policy simulation into one CI command:

```bash
jackline --journal runs.db eval cases.json --out previous.json   # once, from a known-good run
jackline --journal runs.db gate cases.json \
  --baseline previous.json \
  --judge-model myapp.models:cheap_judge --rubric "Pass when accurate." --judge-budget-usd 0.05 \
  --calibrate runs.db.annotations.jsonl --min-kappa 0.6 --min-accuracy 0.85 \
  --policy candidate-policy.json --since 30d --max-blocked-runs 0 \
  --out gate-report.json
```

The gate runs the same eval/replay/judge flow as `jackline eval`, requires no
failed cases and no baseline regressions, checks calibration kappa/accuracy
when thresholds are given (missing/undefined kappa fails a `--min-kappa` gate),
and simulates `--policy` over recorded library runs, failing when more than
`--max-blocked-runs` runs would be blocked. `--since` limits simulation to
recent runs. The JSON report (`jackline-ci-gate/1`) has `ok`, a `checks` list
(`eval`, optional `judge_calibration`, optional `policy_simulation` with
`runs_blocked`/`runs_need_human`/`runs`/`evaluated`), the full `eval` report and
`policy_simulation` details; the process exits 0 only when every check passes.
Use `--json` for machine-readable output and `--out` to persist the report.

## Datasets and workflow in DevTools

Start `jackline ui --journal runs.db --dataset tests/eval/cases.json` to browse
dataset cases and run them against the journal (`POST /api/datasets/run`, no
agent/judge execution). Annotations now carry `status` (`open`/`in_progress`/
`resolved`) and an optional `assignee` for review queues; filter with
`jackline annotations --status open --assignee alice` or update with
`--update ID --status resolved --assignee bob`. `--bulk-update ID...` applies
the same status/assignee to several items, and `--comment ID --text ...` appends
append-only review comments (visible as `comments` on each annotation).
`--adjudicate ID --label ... --note ...` records a reviewer decision while
preserving the original label, and `--agreement` reports pairwise percent
agreement and Cohen's kappa across binary SME labels (`good`/`bad` vocabularies,
customizable in the Python API).
