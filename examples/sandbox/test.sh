#!/usr/bin/env bash
# Bring the sandbox up with a locally built gateway and check that the only
# way out is the proxy, and that it allows only what's listed.
set -euo pipefail
cd "$(dirname "$0")"
export JACKLINE_GATEWAY_KEY=test-key-$RANDOM
# The gateway now refuses an empty provider key at startup (env or *_FILE);
# the recipe doesn't call a model, so a placeholder is enough.
export OPENAI_API_KEY="${OPENAI_API_KEY:-sk-sandbox-test}"
dc() { docker compose -f compose.yaml -f compose.test.yaml "$@"; }
trap 'dc logs gateway | tail -20; dc down -v >/dev/null 2>&1' EXIT
dc up -d --quiet-pull
for _ in $(seq 1 30); do
  dc exec -T agent curl -s -o /dev/null http://gateway:8080/healthz && break
  sleep 1
done
code() { dc exec -T agent curl -s -o /dev/null -w '%{http_code}' --max-time 10 "$@" || true; }
allowed=$(code http://allowed/)
other=$(code http://other/)
direct=$(code --noproxy '*' http://allowed/)
echo "allowed=$allowed other=$other direct=$direct"
[ "$allowed" = "200" ] || { echo "an allowed host should answer"; exit 1; }
[ "$other" = "403" ] || { echo "a host not in allow_hosts should be refused by the proxy"; exit 1; }
[ "$direct" = "000" ] || { echo "the agent shouldn't reach anything without the proxy"; exit 1; }
dc exec -T gateway jackline-gateway verify --config /etc/jackline/jackline.toml
echo "sandbox recipe: ok"
