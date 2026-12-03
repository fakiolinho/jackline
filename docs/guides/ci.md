# Check agents in CI

**What you'll do:** add three Jackline checks to your CI: `jackline check` (lint agent code), `jackline verify` (replay every recorded run offline) and `jackline replay` (replay one run), plus a guard that keeps your exported policy file in sync. Then wire them into a GitHub Actions workflow.

**Prerequisites:**

- Recorded runs committed to your repository, as set up in [Testing with replay](testing-with-replay.md). This page uses the same project layout.
- The CLI basics from [CLI reference](../reference/cli.md).

All three commands run offline. They need no API key and make no model or tool calls.

## Global flags go before the command

`--journal` and `--json` belong to `jackline` itself, so they come **before** the command name:

```console
$ jackline --journal tests/fixtures/runs.db verify myapp.agents:support
```

Putting them after fails:

```console
$ jackline verify myapp.agents:support --journal tests/fixtures/runs.db
usage: jackline [-h] [--journal JOURNAL] [--json]
                {runs,show,explain,replay,verify,check} ...
jackline: error: unrecognized arguments: --journal tests/fixtures/runs.db
```

## 1. Lint agent code with `jackline check`

`jackline check PATH...` looks inside agent functions (functions whose first parameter is `run`, or is annotated `...Run`) for calls that break replay or bypass Jackline:

```python
# myapp/sloppy.py
import time
import uuid

import httpx
import jackline as jl


async def triage(run: jl.Run, ticket_id: str) -> dict:
    started = time.time()
    request_id = uuid.uuid4()
    page = httpx.get(f"https://tickets.example.com/{ticket_id}")
    return {"started": started, "id": str(request_id), "page": page.text}
```

```console
$ jackline check myapp/
myapp/sloppy.py:9: time.time — use run.now()
myapp/sloppy.py:10: uuid.uuid4 — use run.uuid()
myapp/sloppy.py:11: httpx.get — calls the outside world without Jackline (spec N1); wrap it in a @jl.tool
3 findings in 3 files (best-effort: this can't see everything)
$ echo $?
1
```

It exits 1 when it finds anything, 0 when it doesn't. It flags `time.time`, `time.monotonic`, `datetime.now`, `datetime.utcnow`, `uuid.uuid4`, `os.urandom`, `random.*`, `asyncio.gather`, calls through `requests`, `httpx`, `urllib`, `aiohttp`, `subprocess` and `socket`, and direct `*.messages.create` model calls.

It is a best-effort check on the syntax. It doesn't follow helper functions, and it misses aliased imports such as `from time import time`. Replay catches what it misses.

## 2. Replay everything with `jackline verify`

`jackline verify module:function` replays every finished run (status `completed` or `failed`) in the journal with your current code:

```console
$ jackline --journal tests/fixtures/runs.db verify myapp.agents:support
✅ delivered-1042

1/1 runs replay cleanly
```

After someone changed the system prompt from "one sentence" to "two sentences":

```console
$ jackline --journal tests/fixtures/runs.db verify myapp.agents:support
❌ delivered-1042: replay diverged at root#1: `mock:support` was called with different arguments
  recorded: {"messages":[{"content":"Answer in one sentence.","role":"system"},{"content":{"id":"1042","status":"delivered","total":42.5},"role":"user"}]}
  this run: {"messages":[{"content":"Answer in two sentences.","role":"system"},{"content":{"id":"1042","status":"delivered","total":42.5},"role":"user"}]}

0/1 runs replay cleanly
$ echo $?
1
```

The module is imported from the current directory, so run the command from your project root. The agent function is called with the arguments recorded in each run.

`--json` gives one object per run:

```console
$ jackline --journal tests/fixtures/runs.db --json verify myapp.agents:support
[
  {
    "run_id": "delivered-1042",
    "ok": true,
    "status": "completed"
  }
]
```

## 3. Replay one run with `jackline replay`

To check a single run, for example one copied from production into the repository after an incident:

```console
$ jackline --journal tests/fixtures/runs.db replay myapp.agents:support delivered-1042
✅ delivered-1042 replayed offline (completed), no model or tool calls
```

It exits 1 on a divergence or an unknown run (`❌ nope: run `nope` is not in this journal`).

## 4. Keep the reviewed policy file in sync

If you export your policy for review ([Policy recipes](policy-recipes.md#recipe-6-export-a-policy-for-review)), make CI fail when the code and the file disagree:

```python
# myapp/policy.py
import jackline as jl

POLICY = jl.Policy([
    jl.requires_trusted("send_reply", otherwise="approve"),
])
```

```python
# scripts/export_policy.py
"""Write the policy to policy.yaml for review."""
from myapp.policy import POLICY

POLICY.export("policy.yaml")
```

```console
$ python -m scripts.export_policy && git diff --exit-code policy.yaml
```

`git diff --exit-code` fails the step if the export changed the committed file, so every policy change is visible in a pull request. Install PyYAML in CI if you commit YAML; without it the export writes JSON.

## 5. Put it together in GitHub Actions

`.github/workflows/agents.yml`:

```yaml
name: Agents

on:
  pull_request:
  push:
    branches: [main]

jobs:
  jackline:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4

      - uses: actions/setup-python@v5
        with:
          python-version: "3.12"

      # Jackline isn't on PyPI yet, so it is built from source, which needs Rust.
      - uses: dtolnay/rust-toolchain@stable

      - name: Install
        run: |
          python -m pip install --upgrade pip
          pip install "jackline @ git+https://github.com/fakiolinho/jackline@main" pytest pytest-asyncio pyyaml
          pip install -e .

      - name: Lint agent code
        run: jackline check myapp/

      - name: Unit and replay tests
        run: pytest -q

      - name: Replay every recorded run
        run: |
          test -s tests/fixtures/runs.db
          jackline --journal tests/fixtures/runs.db --json verify myapp.agents:support > verify.json
          python -c "import json, sys; r = json.load(open('verify.json')); sys.exit(0 if r else 'no runs were replayed')"

      - name: Policy file is up to date
        run: |
          python -m scripts.export_policy
          git diff --exit-code policy.yaml
```

Notes on the workflow:

- **Pin the Jackline version.** Replace `@main` with a commit SHA or tag, so a Jackline change can't break your CI unannounced. The journal format may still change before a release.
- **`pip install -e .`** assumes your project is installable. Otherwise install its dependencies and keep `pythonpath = ["."]` in your pytest config, as in [Testing with replay](testing-with-replay.md).
- **The `test -s` and the JSON check** guard against a silent pass. A missing journal path is an error (exit code 2), but an empty journal, or one with no finished runs, reports `0/0 runs replay cleanly` with exit code 0.
- **No secrets are needed.** Replay never calls a model, so `ANTHROPIC_API_KEY` doesn't need to be in CI.

!!! note "What was checked"
    Each `jackline` and `python` command above was run locally against a scratch project, and the outputs on this page are real. The workflow file itself, including installing Jackline from git on a GitHub runner, has not been run in GitHub Actions.

## What can go wrong

- **`unrecognized arguments: --journal ...`.** Put global flags before the command.
- **`0/0 runs replay cleanly` and a green build.** No finished runs in the journal. Use the guards above.
- **`error: no journal at ...`.** Wrong `--journal` path, or the command isn't run from where the journal is.
- **`error: can't import ...` or `error: ... has no ...` from `jackline verify`.** The `module:function` spec is wrong, or the command isn't run from the project root (exit code 2).
- **A divergence in CI but not locally.** Something in the agent depends on the environment: the clock, an environment variable, the order of a set. Use `run.now()`, `run.random()`, and pass configuration as agent arguments.
- **Divergences after upgrading Jackline or the `anthropic` SDK.** A different request shape is a different call. Re-record ([Testing with replay](testing-with-replay.md)), and review the diff.
- **`jackline check` passes but replay fails.** The lint can't see everything. Replay is the real test.
