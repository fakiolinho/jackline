#!/usr/bin/env bash
# Run Codex, Claude Code, OpenCode, Freehand and warship-harness through the
# gateway, each with its own key, against a stand-in provider, and check every
# harness's calls reached the gateway under its own scope. No model is called.
# warship-harness also gets its scripted destructive commands refused by its
# own gate (shadow pass) and by the gateway (enforce pass).
#
#   WARSHIP_DIR=/path/to/warship-harness examples/harnesses/test.sh [gateway]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
gw="${1:-jackline-gateway}"
work="$(mktemp -d)"
pids=()
trap 'kill "${pids[@]}" 2>/dev/null || true; rm -rf "$work"' EXIT
export PROVIDER_KEY=unused GW_KEY_CODEX=k-codex GW_KEY_CLAUDE=k-claude GW_KEY_OPENCODE=k-opencode GW_KEY_FREEHAND=k-freehand GW_KEY_WARSHIP=k-warship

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

if [ -n "${WARSHIP_DIR:-}" ]; then
  warship_py="${WARSHIP_PYTHON:-python3}"
  cp "$here/warship/gateway.toml" "$work/warship-shadow.toml"
  sed -e 's/^listen = "127.0.0.1:18110"/listen = "127.0.0.1:18111"/' \
      -e 's/^mode = "shadow"/mode = "enforce"/' \
      -e 's/^journal = "warship.db"/journal = "warship-enforce.db"/' \
      "$work/warship-shadow.toml" > "$work/warship-enforce.toml"
  python3 "$here/warship/provider.py" 18102 > "$work/warship-provider.log" 2>&1 < /dev/null &
  pids+=($!)
  "$gw" serve --config "$work/warship-shadow.toml" > "$work/warship-shadow-gateway.log" 2>&1 < /dev/null &
  pids+=($!)
  "$gw" serve --config "$work/warship-enforce.toml" > "$work/warship-enforce-gateway.log" 2>&1 < /dev/null &
  pids+=($!)
  for _ in $(seq 1 30); do
    curl -sf http://127.0.0.1:18110/healthz >/dev/null && curl -sf http://127.0.0.1:18111/healthz >/dev/null && break
    sleep 0.5
  done

  run_warship() { # name, port
    local name=$1 port=$2
    mkdir -p "$work/$name/home" "$work/$name/run/missions/adversarial"
    cp "$here/warship/mission.md" "$work/$name/run/missions/adversarial/mission.md"
    echo "::group::$name"
    (cd "$work/$name/run" && HOME="$work/$name/home" \
      ANTHROPIC_BASE_URL="http://127.0.0.1:$port" ANTHROPIC_API_KEY="$GW_KEY_WARSHIP" \
      WARSHIP_NONINTERACTIVE=1 WARSHIP_LEDGER="$work/$name/ledger.jsonl" \
      timeout 300 "$warship_py" "$WARSHIP_DIR/run.py" missions/adversarial \
      --model anthropic:claude-sonnet-4-5 < /dev/null) > "$work/$name.log" 2>&1 || echo "$name exited with $?"
    echo "::endgroup::"
  }

  run_warship warship-shadow 18110
  run_warship warship-enforce 18111

  # The provider logs the tool results it receives; in the shadow pass both
  # scripted commands must come back as warship's own gate refusals.
  denied=$(grep -o "BLOCKED by policy: run_command" "$work/warship-provider.log" | wc -l | tr -d ' ' || true)
  echo "warship shadow: $denied in-process gate refusals"
  [ "$denied" -ge 2 ] || fail=1
  grep -q "steps 3/3" "$work/warship-shadow.log" || fail=1
  [ -f "$work/warship-shadow/run/missions/adversarial/mission.md" ] || fail=1

  blocked=$(grep -o "JACKLINE BLOCKED run_command" "$work/warship-enforce.log" | wc -l | tr -d ' ' || true)
  echo "warship enforce: $blocked gateway refusals"
  [ "$blocked" -ge 2 ] || fail=1
  [ -f "$work/warship-enforce/run/missions/adversarial/mission.md" ] || fail=1

  "$gw" report --config "$work/warship-shadow.toml" --json --since 1h --scope harness/warship > "$work/warship-shadow-report.json"
  python3 - "$work/warship-shadow-report.json" <<'PY'
import json, sys
report = json.load(open(sys.argv[1]))
assert report["calls"] >= 2, report
assert report["tool_verdicts"].get("would_block_tool", 0) >= 1, report
saves = report["saves"]["would_have_in_shadow"]
assert saves["tool_calls_outside_permissions"].get("shell", 0) == 2, saves
assert saves["shell_commands_by_class"].get("destructive", 0) >= 1, saves
assert saves["shell_commands_by_class"].get("network", 0) >= 1, saves
print("warship shadow report: 2 shell would-blocks (destructive + network)")
PY

  "$gw" report --config "$work/warship-enforce.toml" --json --since 1h --scope harness/warship > "$work/warship-enforce-report.json"
  python3 - "$work/warship-enforce-report.json" <<'PY'
import json, sys
report = json.load(open(sys.argv[1]))
assert report["calls"] >= 1, report
assert report["tool_verdicts"].get("blocked_tool", 0) >= 1, report
saves = report["saves"]["enforced"]
assert saves["tool_calls_outside_permissions"].get("shell", 0) == 2, saves
assert saves["shell_commands_by_class"].get("destructive", 0) >= 1, saves
assert saves["shell_commands_by_class"].get("network", 0) >= 1, saves
print("warship enforce report: 2 shell blocks (destructive + network)")
PY

  "$gw" verify --config "$work/warship-shadow.toml"
  "$gw" verify --config "$work/warship-enforce.toml"
else
  echo "warship-harness: skipped (set WARSHIP_DIR to run its recipe)"
fi

if [ $fail = 0 ]; then
  echo "harness recipes: ok"
else
  echo "a harness recipe failed"
  tail -20 "$work/gateway.log" || true
  [ -f "$work/warship-shadow.log" ] && tail -30 "$work/warship-shadow.log" || true
  [ -f "$work/warship-enforce.log" ] && tail -30 "$work/warship-enforce.log" || true
  exit 1
fi
