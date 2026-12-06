#!/usr/bin/env bash
# Run Codex, Claude Code, OpenCode and Freehand through the gateway, each with
# its own key, against a stand-in provider, and check every harness's calls
# reached the gateway under its own scope. No model is called.
#
#   examples/harnesses/test.sh [path/to/jackline-gateway]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
gw="${1:-jackline-gateway}"
work="$(mktemp -d)"
pids=()
trap 'kill "${pids[@]}" 2>/dev/null || true; rm -rf "$work"' EXIT
export PROVIDER_KEY=unused GW_KEY_CODEX=k-codex GW_KEY_CLAUDE=k-claude GW_KEY_OPENCODE=k-opencode GW_KEY_FREEHAND=k-freehand

cp "$here/gateway.toml" "$here/provider.toml" "$work/"
"$gw" serve --config "$work/provider.toml" > "$work/provider.log" 2>&1 < /dev/null &
pids=($!)
"$gw" serve --config "$work/gateway.toml" > "$work/gateway.log" 2>&1 < /dev/null &
pids+=($!)
for _ in $(seq 1 30); do curl -sf http://127.0.0.1:18100/healthz >/dev/null && break; sleep 0.5; done

run() { # name, then the command; each harness gets its own HOME and folder
  local name=$1; shift
  mkdir -p "$work/$name/home" "$work/$name/project"
  echo "::group::$name"
  (cd "$work/$name/project" && HOME="$work/$name/home" timeout 300 "$@" < /dev/null) || echo "$name exited with $?"
  echo "::endgroup::"
}

mkdir -p "$work/codex/home/.codex" && cp "$here/codex/config.toml" "$work/codex/home/.codex/"
run codex codex exec --skip-git-repo-check "Say hi"

run claude-code env ANTHROPIC_BASE_URL=http://127.0.0.1:18100 ANTHROPIC_API_KEY="$GW_KEY_CLAUDE" \
  ANTHROPIC_MODEL=claude-opus-5-5 ANTHROPIC_DEFAULT_HAIKU_MODEL=claude-opus-5-5 \
  CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1 \
  claude --bare -p "Say hi"

mkdir -p "$work/opencode/project" && cp "$here/opencode.json" "$work/opencode/project/"
run opencode opencode run "Say hi"

run freehand freehand --provider openai-chat --api-base http://127.0.0.1:18100/v1 \
  --api-key-env GW_KEY_FREEHAND --model gpt-test -p "Say hi"

# Every harness's calls are in the journal, under its own scope.
fail=0
for scope in harness/codex harness/claude-code harness/opencode harness/freehand; do
  n=$("$gw" report --config "$work/gateway.toml" --json --since 1h --scope "$scope" | python3 -c "import json,sys; print(json.load(sys.stdin)['calls'])")
  echo "$scope: $n calls"
  [ "$n" -gt 0 ] || fail=1
done
"$gw" verify --config "$work/gateway.toml"
[ $fail = 0 ] && echo "harness recipes: ok" || { echo "a harness's calls didn't reach the gateway"; tail -20 "$work/gateway.log"; exit 1; }
