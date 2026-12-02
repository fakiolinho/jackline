# Help coding agents write correct Jackline code

**What you'll do:** give coding agents such as Claude Code the two files Jackline ships for them, `llms.txt` and `docs/AGENTS.template.md`, make them run Jackline's checks before they finish, and review the changes they make that weaken safety.

**Prerequisites:**

- A project that uses Jackline, with the layout from [Testing with replay](testing-with-replay.md) (recorded runs in `tests/fixtures/runs.db`).
- A coding agent that reads instruction files from the repository (`AGENTS.md`, `CLAUDE.md` or similar).

## Why this matters

Jackline code has rules a model won't guess from general Python knowledge. It will happily write `time.time()` inside an agent function (replay breaks), `str(handle)` (raises `jl.HandleMisuse`), `asyncio.gather` over effects (call identities become unstable), or `run.reveal()` on every result (the whole run becomes untrusted and the policy refuses everything). It may also "fix" a refusal by loosening the policy or marking a tool `trusted`, which removes the protection you set up.

## The two files

| File | What it is | Size |
|---|---|---|
| `llms.txt` (repository root) | A compact reference to the whole API: the shape of a program, the rules for agent functions, calls, budgets, tools, capabilities, labels, policy, approvals, resume, replay, tests and the CLI. | About 130 lines |
| `docs/AGENTS.template.md` | Short instructions for agents working in *your* project: the rules to follow and the checks to run before finishing. | About 25 lines |

`llms.txt` describes the code at the commit it comes from. Take it from the same Jackline version you install.

## 1. Add the instructions file

Copy the template into your project root:

```console
$ cp path/to/jackline/docs/AGENTS.template.md AGENTS.md
```

Then edit it:

- **Fix the `verify` command.** The template's last command puts `--journal` after `verify`, which the CLI rejects (`unrecognized arguments`). Write it as:

    ```bash
    jackline --journal tests/fixtures/runs.db verify myapp.agents:main
    ```

- **Replace the placeholders** (`src/`, `myapp.agents:main`) with your paths and agent functions. List every agent function you have recorded runs for.
- **Add your project's specifics**: which tools are irreversible and why, where the policy lives, who may change it, and how to re-record runs (for example `python -m scripts.record`).

For Claude Code, which reads `CLAUDE.md`, either name the file `CLAUDE.md` or keep `AGENTS.md` and import it from `CLAUDE.md` with a line containing only `@AGENTS.md`.

## 2. Give the agent the API reference

Put `llms.txt` where the agent can read it, and point to it from your instructions file. Copy it into the repository so it matches the version you pinned:

```console
$ cp path/to/jackline/llms.txt docs/jackline-llms.txt
```

```markdown
## Jackline

The Jackline API reference is in docs/jackline-llms.txt. Read it before writing or changing agent code.
```

Copying is better than linking to the file on GitHub: the copy matches the version you installed, and it changes only when you upgrade on purpose.

## 3. Make the agent run the checks

The template ends with two commands. Ask the agent to run both, and to report the results, before it says a change is done:

```console
$ jackline check myapp/
0 findings in 3 files (best-effort: this can't see everything)
```

```console
$ jackline --journal tests/fixtures/runs.db verify myapp.agents:support
✅ delivered-1042

1/1 runs replay cleanly
```

`jackline check` finds non-deterministic and unmediated calls in agent functions. `jackline verify` replays every recorded run with the changed code. Both exit non-zero on a problem, so an agent that runs them sees the failure. See [CI](ci.md) for what each one catches and misses.

When `verify` reports a `Divergence`, the template asks the agent to say whether the change is wrong or the recording needs updating. Hold it to that: a re-recorded journal in a change should come with a reason.

## 4. Review what the agent changed

The template tells agents not to loosen policy, widen capabilities, or add `run.endorse` / `run.declassify` without saying why. Check that they didn't. This lists the added lines that touch trust in a branch:

```console
$ git diff main -U0 -- '*.py' | grep -E '^\+.*(endorse\(|declassify\(|trusted\(|\.narrow\(|Policy\(|grants=|allow_code_change|independent_of_args)'
+@jl.tool(effect="read_only", output=jl.trusted())
+x = run.endorse(h, reason="ok")
```

For each hit, ask: is this data really from our own systems? Is the check really reliable whatever input it gets? Is the narrower capability actually narrower? If you export your policy to a file and check it in CI ([CI](ci.md#4-keep-the-reviewed-policy-file-in-sync)), policy changes also show up as a diff of `policy.yaml`.

Also look for:

- new tools without `effect=` (they default to `irreversible`, which is safe but may be wrong) or `read_only` tools that actually change something;
- irreversible tools without `ctx: jl.EffectContext` and `reconcile=`;
- model or HTTP clients called directly instead of through `run.llm` or a `@jl.tool`.

## What can go wrong

- **The agent uses the API from the draft spec.** `docs/spec/python-api.md` describes some things that don't exist yet, such as `jl.replay(..., policy=...)`, `models=` on `jl.start`, or `jackline snapshot`. Point agents at `llms.txt`, which follows the code.
- **The agent uses an old `llms.txt`.** After upgrading Jackline, copy the new one.
- **The agent "fixes" refusals by loosening policy.** That's what step 4 catches. A refusal is often correct; ask for an explanation of why the data should be trusted.
- **The agent can't run the checks.** It needs the project's environment with Jackline installed, and the commands run from the project root.
- **Instructions are advice, not enforcement.** A coding agent can ignore an instruction file. The guarantees come from the kernel, the replay checks in CI and your review, not from `AGENTS.md`.
