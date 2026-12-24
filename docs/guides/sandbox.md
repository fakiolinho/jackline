# Hardened coding-agent sandbox

`jackline sandbox` generates and runs a disposable two-network Docker sandbox
for a coding agent. The agent has no route out: it sits on an internal Docker
network and the Jackline gateway is the only dual-homed service, exposing the
model API (`gateway:8080`) and the egress proxy (`gateway:3128`).

## Generate

```bash
jackline sandbox init ./agent-sandbox --repo ~/src/my-repo
# optional: repeatable allow-list for the egress proxy
jackline sandbox init ./agent-sandbox --repo ~/src/my-repo \
  --allow-host pypi.org --allow-host github.com
```

This writes `compose.yaml`, `jackline.toml` and (unless `--repo` is given) a
fresh `workspace/` directory. The generated agent service defaults to:

- `read_only: true` root filesystem, with only `/tmp` and `/run` writable tmpfs
  (`noexec,nosuid`);
- `cap_drop: [ALL]` and `no-new-privileges:true`;
- `pids_limit`, `mem_limit` and `cpus` bounds;
- exactly one host mount: the repository (`--repo`) at `/workspace` (`--workspace`);
- proxy environment variables pointing at `gateway:3128`, with the scope
  percent-encoded in the proxy URL, and `OPENAI_BASE_URL` pointing at the gateway.

It never mounts the Docker socket, SSH keys, cloud credentials, browser
profiles or the host home directory. `init` refuses to mount `/`, your home
directory or any ancestor of your home directory. Existing generated files
require `--force` to overwrite.

The gateway holds `OPENAI_API_KEY` from the host environment; the agent receives
only the scoped `JACKLINE_GATEWAY_KEY`. The generated `jackline.toml` enforces
the coding policy (`run_shell` with `approve = ["network"]`, `edit_file` with
`otherwise = "approve"`), the egress allow-list, and a per-task budget.

## Run and stop

```bash
export JACKLINE_GATEWAY_KEY=$(openssl rand -hex 24) OPENAI_API_KEY=sk-...
jackline sandbox up ./agent-sandbox
# use --no-detach to run in the foreground, and AGENT_IMAGE=... to choose the agent image
docker compose -f ./agent-sandbox/compose.yaml exec agent sh
jackline sandbox down ./agent-sandbox
```

`JACKLINE_DOCKER` can point at another compose-compatible CLI (for example a
Docker context command); OrbStack and Docker Desktop work through the normal
`docker` CLI. `down --volumes` removes the journal volume.

## What the sandbox does not change

The sandbox contains untrusted shell/code execution and network access; policy,
budgets, approvals, redaction and journaling remain enforced by the gateway.
Host-level controls (hardware keys, OS egress firewall, binary authorization,
and keeping secrets out of the sandbox environment) are complementary layers
described in [Coding-agent guardrails](coding-agent-guardrails.md).
