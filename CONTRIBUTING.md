# Contributing to Jackline

Thanks for helping. Jackline is a safety library: people rely on it to stop agents from overspending, leaking data or taking actions nobody approved. That shapes how we work. Changes are small and reviewed, behaviour is tested, and nothing weakens a guarantee by accident.

By taking part you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md).

## Ways to help

- **Report a bug** with a minimal reproduction. [`jackline.mock`](https://fakiolinho.github.io/jackline/reference/python-api/) lets you reproduce without an API key.
- **Report a security problem privately.** Any way around a budget, policy, capability or approval counts. See [SECURITY.md](SECURITY.md). Please don't open a public issue for these.
- **Improve the docs.** If something confused you, it will confuse the next person.
- **Pick up an issue** labelled `good first issue` or `help wanted`. Comment first, so two people don't do the same work.
- **Propose a feature** in an issue before writing a large change, especially anything that touches the spec.

## Set up

You need Rust (stable) and [uv](https://docs.astral.sh/uv/).

```bash
git clone https://github.com/fakiolinho/jackline && cd jackline
```

```bash
uv venv --python 3.12 && uv pip install maturin pytest pytest-asyncio pydantic anthropic
```

```bash
.venv/bin/maturin develop --uv
```

```bash
uvx pre-commit install
```

The last command runs the formatters and linters on every commit.

## The checks

These are the checks CI runs on every pull request. Run them locally before you push.

| Check | Command |
|---|---|
| Rust tests | `cargo test --workspace --exclude jackline-py` |
| Python tests | `.venv/bin/pytest` |
| Demos | `for d in examples/*.py; do .venv/bin/python "$d"; done` |
| Formatters and linters | `uvx pre-commit run --all-files` |
| Docs | `uvx --with-requirements docs/requirements.txt mkdocs build --strict` |
| Dependency audit | `cargo deny check` (`cargo install cargo-deny`), `npm audit --prefix typescript` |

The tools behind the formatter and linter row:

- **Rust:** `rustfmt`, and `clippy` with warnings treated as errors.
- **Python:** `ruff check` and `ruff format`. The config is in `pyproject.toml`.
- **TOML:** `taplo`.
- **YAML and JSON:** Prettier.

Rebuild the extension with `maturin develop --uv` after changing anything under `crates/`.

The Rust tests exclude `jackline-py`, because that crate is a Python extension and can't link on its own. It's covered by the Python tests.

Some gateway tests need Redis; they're skipped unless `JACKLINE_TEST_REDIS_URL` is set (for example `docker run -d -p 6379:6379 redis:7-alpine` and `JACKLINE_TEST_REDIS_URL=redis://127.0.0.1:6379`). CI also reports line coverage in the Coverage job's summary.

### Fuzzing

`fuzz/` has fuzz targets for the code that reads untrusted input: the canonical encoder, the gateway's event-stream reader, the tool gate, redaction, the config loader and policy checks. Each checks properties, not only that nothing panics. For example, the output can't depend on how a stream was cut, shadow mode can't change a stream, and redacting twice can't find more. They need a nightly toolchain and `cargo install cargo-fuzz`:

```bash
cd fuzz && cargo +nightly fuzz run tool_gate -O corpus/tool_gate seeds/tool_gate -- -max_total_time=60
```

The Fuzz workflow runs each target for a minute on pull requests that touch the crates, and for twenty minutes nightly. If it finds something, add the input under `fuzz/seeds/<target>/` and a regular unit test for the fix.

To preview the docs while you edit them:

```bash
uvx --with-requirements docs/requirements.txt mkdocs serve
```

## How the code is organised

| Path | What it is |
|---|---|
| `crates/jackline-core` | The kernel: canonical encoding, journal entries and hash chain, price table, the run state machine |
| `crates/jackline-budget` | The budget ledger (property-tested) |
| `crates/jackline-policy` | Labels, policy rules and capability constraints |
| `crates/jackline-journal` | SQLite journal store |
| `crates/jackline-py` | Python binding (PyO3) |
| `python/jackline` | The Python package and CLI |
| `docs/` | The documentation site (MkDocs) and the design specs under `docs/spec/` |
| `benchmarks/` | AgentDojo evaluation |

The kernel is sans-IO. It never performs a call itself; it decides, labels and journals, and the host executes. Keep it that way. New effects go through the propose/complete protocol described in [docs/spec/kernel-architecture.md](docs/spec/kernel-architecture.md).

## Rules for changes

1. **Guarantees come first.** [docs/spec/guarantees.md](docs/spec/guarantees.md) is the contract. A change that alters a promise updates the spec in the same pull request and explains why.
2. **Fail closed.** When the kernel can't be sure a call is allowed, it refuses. Never "allow and log".
3. **Test the behaviour, including the refusal.** Every new rule needs a test where it fires and one where it doesn't. Security fixes need a regression test that fails without the fix.
4. **Keep the journal compatible.** A journal recorded by the last release must still replay and verify. If the format has to change, version it and add a migration test.
5. **Determinism matters.** Anything written to the journal goes through canonical encoding. No wall-clock time, randomness or iteration over unordered maps without going through the kernel.
6. **Explain refusals.** Every refusal names the rule that fired and traces the data back to its source. Model-facing messages never repeat attacker-controlled text.
7. **Small pull requests.** One change per pull request is easier to review and to revert.

## Commit messages and pull requests

- Write the subject line in the imperative ("Add no_flow destination check"), under about 70 characters. Use the body to explain *why*.
- Fill in the pull request template. It includes a short safety checklist.
- Add a line to [CHANGELOG.md](CHANGELOG.md) under "Unreleased" for anything a user would notice.
- CI must pass. A maintainer reviews every pull request; changes to `crates/jackline-core` or `crates/jackline-policy` get a second careful read.

## Releases

Maintainers release by pushing a version tag. See [RELEASING.md](RELEASING.md).

## Licence

Jackline is MIT-licensed. By contributing, you agree that your contributions are licensed under the same terms.
