# Changelog

All notable changes to Jackline are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [semantic versioning](https://semver.org/). Before 1.0, minor versions may contain breaking changes, always listed under "Breaking".

## [Unreleased]

### Added

- **Journal and offline replay (M1).** Every effect is journaled in a hash-chained SQLite journal before it runs. Recorded runs replay with no network, and `Divergence` names the exact call that changed.
- **Hard budgets (M2).** Each call's worst-case cost is reserved before it runs, across money, tokens, steps and a deadline. Sub-agents get carved budgets. Prices are computed in Rust from a versioned price table.
- **Capabilities, labels and data-flow policy (M3).** Capabilities can only be narrowed. Values carry labels for integrity, readers, tags and sources. The `requires_trusted`, `no_flow` and `approve_if_untrusted` rules are checked on every call, along with checked endorsements and MCP manifest pinning.
- **Approvals and crash-safe resume (M4).** Approvals are bound to the exact call. Runs can pause for a human and resume in another process. Irreversible calls interrupted by a crash become `in_doubt` and are never re-run automatically.
- **Agent loops and CLI (M5).** `run.agent(...)` runs tool-using loops. The CLI covers `runs`, `show`, `explain`, `replay`, `verify` and `check`. There's also `llms.txt` and an AGENTS.md template for coding agents.
- **Anthropic adapter,** with server-side refusal fallbacks and structured output.
- **AgentDojo benchmark harness.** It includes a free scripted evaluation and a runner for real models with a hard spending cap.
- **Project infrastructure:**
  - A documentation site.
  - Contributing guide, Code of Conduct and security policy.
  - Pull request and issue templates.
  - Formatters and linters: rustfmt, clippy, ruff, taplo, Prettier and actionlint, run by pre-commit and CI.
  - CI on pull requests, a docs and package-index deploy on every push to `main`, and versioned releases from tags (GitHub Releases, a pip index on GitHub Pages, and a container on ghcr.io).
