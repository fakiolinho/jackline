## Before you open this

- [ ] There's an issue for this change, or it's small enough not to need one: Fixes #
- [ ] I read [CONTRIBUTING.md](https://github.com/fakiolinho/jackline/blob/main/CONTRIBUTING.md).

## What this changes

<!-- One or two sentences: what changes for someone using Jackline, and why. Then the details, as a short list. -->

## Type of change

- [ ] Gateway feature or fix
- [ ] Library feature or fix (kernel, Python, TypeScript)
- [ ] Closes an enforcement gap
- [ ] Integration (a harness, framework or provider)
- [ ] Change to a guarantee, the journal format, the config or the public API (needs an entry under "Breaking" in CHANGELOG.md)
- [ ] Documentation, packaging, build, CI or tooling

## Safety checklist

<!-- Jackline is a safety layer. Tick what holds; say why if something doesn't apply. -->

- [ ] No promise in [docs/spec/guarantees.md](../docs/spec/guarantees.md) or the [gateway spec](../docs/spec/gateway.md) is weakened, or the spec is updated here and the change explained.
- [ ] Refusals still fail closed: when unsure, Jackline refuses rather than allows.
- [ ] Shadow mode still leaves requests and responses unchanged (or the change is opt-in and documented).
- [ ] Journals from the previous release still load and verify, or the format change is versioned and documented.
- [ ] No new way for model or tool output to reach a tool without its label.
- [ ] Anything that reads untrusted input (model output, tool calls, requests) has tests for hostile input, and a fuzz target if it parses.

## Docs

- [ ] User-visible changes are in `CHANGELOG.md` under Unreleased.
- [ ] Docs are updated (guides, spec, `llms.txt` if the public API changed), and `mkdocs build --strict` passes.

## How it was tested

- [ ] `cargo test --workspace --exclude jackline-py`
- [ ] `.venv/bin/pytest` and `npm test --prefix typescript` (if the library changed)
- [ ] `uvx pre-commit run --all-files`
- [ ] Redis tests with `JACKLINE_TEST_REDIS_URL` (if budgets changed)

<!-- What else you ran by hand, and what it showed. -->
