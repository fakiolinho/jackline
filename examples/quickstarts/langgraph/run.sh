#!/usr/bin/env bash
# One command: run a LangGraph agent through Jackline.
#   ./run.sh          no API key: a scripted local model proves the refusal
#   ./run.sh --live   real OpenAI model using .env (OPENAI_API_KEY, GATEWAY_KEY)
set -euo pipefail
cd "$(dirname "$0")"
root="$(cd ../../.. && pwd)"

if [ -f .env ]; then
  set -a; . ./.env; set +a
fi

gateway="${JACKLINE_GATEWAY:-}"
if [ -z "$gateway" ]; then
  for candidate in "$root/target/release/jackline-gateway" "$root/target/debug/jackline-gateway"; do
    if [ -x "$candidate" ]; then gateway="$candidate"; break; fi
  done
fi
if [ -z "$gateway" ]; then
  cargo build --release -p jackline-gateway --manifest-path "$root/Cargo.toml" >/dev/null
  gateway="$root/target/release/jackline-gateway"
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/jl-langgraph-XXXXXX")"
cleanup() {
  [ -n "${model_pid:-}" ] && kill "$model_pid" 2>/dev/null || true
  [ -n "${gateway_pid:-}" ] && kill "$gateway_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

config="$work/jackline.toml"
if [ "${1:-}" = "--live" ]; then
  if [ -z "${OPENAI_API_KEY:-}" ] || [ -z "${GATEWAY_KEY:-}" ]; then
    echo "Set OPENAI_API_KEY and GATEWAY_KEY in .env (see .env.example) for --live." >&2
    exit 1
  fi
  sed "s|journal = \"journal.db\"|journal = \"$work/journal.db\"|; s|127.0.0.1:18080|127.0.0.1:18080|" jackline.toml > "$config"
else
  export OPENAI_API_KEY="sk-demo"
  export GATEWAY_KEY="${GATEWAY_KEY:-gw-local-demo}"
  sed \
    -e "s|journal = \"journal.db\"|journal = \"$work/journal.db\"|" \
    -e "s|https://api.openai.com/v1|http://127.0.0.1:18491/v1|" \
    -e "s|\[prices.\"gpt-5.4-mini\"\]|[prices.\"gpt-test\"]|" \
    -e "s|model = \"gpt-5.4-mini\"|model = \"gpt-test\"|" \
    jackline.toml > "$config"
  python3 "$root/examples/frameworks/fake_model.py" 18491 >/dev/null 2>&1 &
  model_pid=$!
  disown "$model_pid" 2>/dev/null || true
fi

"$gateway" serve --config "$config" >"$work/gateway.log" 2>&1 &
gateway_pid=$!
disown "$gateway_pid" 2>/dev/null || true
for _ in $(seq 1 100); do
  curl -fsS http://127.0.0.1:18080/healthz >/dev/null 2>&1 && break
  sleep 0.1
done

export GATEWAY_URL="http://127.0.0.1:18080"
export JL_MODEL="${JL_MODEL:-gpt-5.4-mini}"
[ "${1:-}" = "--live" ] || export JL_MODEL="gpt-test"
export RAN_FILE="$work/refund-ran"
unset NO_PROXY no_proxy
export NO_PROXY="127.0.0.1,localhost" no_proxy="127.0.0.1,localhost"

uv run -q --no-project --with 'langgraph==1.2.25' --with 'langchain==1.5.2' --with 'langchain-openai==1.8.7' --python 3.12 python agent.py
"$gateway" verify --config "$config" >/dev/null
echo "Journal verified: $work/journal.db"
