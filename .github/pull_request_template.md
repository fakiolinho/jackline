## What this changes

<!-- One or two sentences: what changes for someone using Jackline, and why. Link the issue if there is one (Fixes #123). -->

## Type of change

- [ ] Bug fix
- [ ] New feature
- [ ] Change to a guarantee, the journal format or the public API (needs an entry under "Breaking" in CHANGELOG.md)
- [ ] Documentation only
- [ ] Build, CI or tooling

## Safety checklist

Jackline is a safety library, so changes to the kernel get extra scrutiny.

- [ ] Does this weaken or change any promise in [docs/spec/guarantees.md](../docs/spec/guarantees.md)? If yes, the spec is updated in this PR and the change is explained below.
- [ ] Refusals still fail closed: when unsure, the kernel refuses rather than allows.
- [ ] Recorded journals from the previous release still replay (or the format change is versioned and documented).
- [ ] No new way for model output or tool output to reach a tool without its label.

## How it was tested

<!-- New or changed tests, and anything checked by hand. -->

- [ ] `cargo test --workspace --exclude jackline-py`
- [ ] `.venv/bin/pytest`
- [ ] `uvx pre-commit run --all-files` (formatters and linters)
- [ ] Docs build: `uvx --with-requirements docs/requirements.txt mkdocs build --strict` (if docs changed)

## Checklist

- [ ] Tests added or updated
- [ ] Documentation updated (`docs/`, and `llms.txt` if the public API changed)
- [ ] CHANGELOG.md updated under "Unreleased"
