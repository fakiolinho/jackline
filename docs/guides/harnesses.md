# Harness recipes

How to run four agent harnesses through the [gateway](gateway.md): Codex, Claude Code, OpenCode and Freehand. Each one only needs a base URL and an API key. Give each harness, or each task, its own gateway key that [stands for a scope](gateway.md#scopes-and-runs), so its spending, tool calls and connections are recorded and limited apart, without the harness sending any Jackline header:

```toml
[auth]
keys = [
  { env = "GW_KEY_CODEX", scope = "agents/codex" },
  { env = "GW_KEY_CLAUDE", scope = "agents/claude-code" },
  { env = "GW_KEY_OPENCODE", scope = "agents/opencode" },
  { env = "GW_KEY_FREEHAND", scope = "agents/freehand" },
]
```

The examples assume the gateway at `http://127.0.0.1:8080`. Every recipe is run in CI by the Harness recipes workflow ([`examples/harnesses`](https://github.com/fakiolinho/jackline/tree/main/examples/harnesses)): each harness answers a prompt through the gateway, against a stand-in provider, and the test checks its calls reached the gateway under its own scope. Pull requests use the versions in the table; a weekly run uses the latest ones.

| Harness | Tested version | API it calls |
|---|---|---|
| Codex (`@openai/codex`) | 0.174.0 | OpenAI Responses |
| Claude Code (`@anthropic-ai/claude-code`) | 2.1.197 | Anthropic Messages |
| OpenCode (`opencode-ai`) | 1.19.6 | OpenAI Chat Completions, through `@ai-sdk/openai-compatible` |
| Freehand (`freehand-ai`) | 0.1.3 | Chat Completions with `--provider openai-chat`; Responses or Messages through its gateway config |

## Codex

Codex reads custom providers from the user-level `~/.codex/config.toml` (a project's `.codex/config.toml` can't set them):

```toml
model_provider = "jackline"
model = "gpt-5.5"

[model_providers.jackline]
name = "Jackline gateway"
base_url = "http://127.0.0.1:8080/v1"
env_key = "GW_KEY_CODEX"
wire_api = "responses"
```

```bash
GW_KEY_CODEX=... codex exec --skip-git-repo-check "fix the failing test" < /dev/null
```

`codex exec` reads more of the prompt from standard input when it isn't a terminal, so close it (`< /dev/null`) in scripts.

## Claude Code

```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:8080
export ANTHROPIC_API_KEY="$GW_KEY_CLAUDE"
export ANTHROPIC_MODEL=claude-opus-5-5
export ANTHROPIC_DEFAULT_HAIKU_MODEL=claude-haiku-5-5   # its background tasks
export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
claude -p "fix the failing test"
```

Claude Code sends the key as `x-api-key`; `ANTHROPIC_AUTH_TOKEN` sends it as a bearer token instead. Both work with the gateway. Set the models explicitly so you know which ones are called, and price them under `[prices]` if they aren't built in.

## OpenCode

In the project's `opencode.json` (or `~/.config/opencode/opencode.json`):

```json
{
  "$schema": "https://opencode.ai/config.json",
  "provider": {
    "jackline": {
      "npm": "@ai-sdk/openai-compatible",
      "name": "Jackline gateway",
      "options": {
        "baseURL": "http://127.0.0.1:8080/v1",
        "apiKey": "{env:GW_KEY_OPENCODE}"
      },
      "models": { "gpt-5.5": { "name": "gpt-5.5" } }
    }
  },
  "model": "jackline/gpt-5.5"
}
```

```bash
GW_KEY_OPENCODE=... opencode run "fix the failing test"
```

## Freehand

```bash
GW_KEY_FREEHAND=... freehand --provider openai-chat \
  --api-base http://127.0.0.1:8080/v1 --api-key-env GW_KEY_FREEHAND \
  --model gpt-5.5 -p "fix the failing test"
```

Freehand gives the model a single shell tool, so pair it with [shell command classes](gateway.md#shell-tools) and the [egress proxy](gateway.md#egress-proxy-for-sandboxed-agents); see [Minimal harnesses](minimal-harnesses.md). Its own gateway config (`~/.freehand/config.json`, `gateway.api_base`) can route Claude models to the Messages API and others to Responses.

## What a recipe test doesn't show

The CI test proves each harness's calls go through the gateway, are charged to the right scope and journaled, and that the harness accepts the gateway's responses. It runs against a stand-in, so it doesn't cover a real model's tool calls or long sessions; the [road to production](../production-readiness.md) lists the nightly test against the real APIs that will.
