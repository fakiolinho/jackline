#!/usr/bin/env bash
# One command: run a Laravel AI agent through Jackline.
#   ./run.sh          no API key: scripted local model proves the refusal
#   Composer and PHP 8.3+ are required; the Laravel app is created on first run.
set -euo pipefail
cd "$(dirname "$0")"
root="$(cd ../../.. && pwd)"

if [ ! -f .app/artisan ]; then
  ./setup.sh .app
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

work="$(mktemp -d "${TMPDIR:-/tmp}/jl-laravel-XXXXXX")"
cleanup() {
  [ -n "${model_pid:-}" ] && kill "$model_pid" 2>/dev/null || true
  [ -n "${gateway_pid:-}" ] && kill "$gateway_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

export OPENAI_API_KEY="sk-demo"
export GATEWAY_KEY="${GATEWAY_KEY:-gw-local-demo}"
sed \
  -e "s|journal = \"journal.db\"|journal = \"$work/journal.db\"|" \
  -e "s|https://api.openai.com/v1|http://127.0.0.1:18493/v1|" \
  -e "s|\[prices.\"gpt-5.4-mini\"\]|[prices.\"gpt-test\"]|" \
  jackline.toml > "$work/jackline.toml"

python3 "$root/examples/frameworks/fake_model.py" 18493 >/dev/null 2>&1 &
model_pid=$!
disown "$model_pid" 2>/dev/null || true
"$gateway" serve --config "$work/jackline.toml" >"$work/gateway.log" 2>&1 &
gateway_pid=$!
disown "$gateway_pid" 2>/dev/null || true
for _ in $(seq 1 100); do
  curl -fsS http://127.0.0.1:18080/healthz >/dev/null 2>&1 && break
  sleep 0.1
done

export GATEWAY="http://127.0.0.1:18080"
export GW_KEY="$GATEWAY_KEY"
export JL_MODEL="gpt-test"
export RAN_FILE="$work/refund-ran"
unset NO_PROXY no_proxy
export NO_PROXY="127.0.0.1,localhost" no_proxy="127.0.0.1,localhost"

php .app/artisan jackline:demo
"$gateway" verify --config "$work/jackline.toml" >/dev/null
echo "Journal verified: $work/journal.db"
