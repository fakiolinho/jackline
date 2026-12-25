# Coding-agent guardrails: four layers

Coding agents can turn a pasted GitHub issue comment into a command that runs
with a developer's credentials. Jackline covers the in-path controls; pair
them with OS-level isolation and hardware-backed secrets so a compromised run
has nothing valuable to take.

## 1. Sandbox where the agent executes

Generate a hardened two-network Docker sandbox with `jackline sandbox init DIR
--repo PATH` (read-only root, dropped capabilities, no-new-privileges, resource
limits, only the repo mounted) and start it with `jackline sandbox up DIR`; see
the [sandbox guide](sandbox.md). Or run the agent in your own disposable
container/devcontainer with only the checkout mounted. Do not mount SSH keys, cloud credentials, browser profiles or the host
keychain into it. The [sandbox example](https://github.com/fakiolinho/jackline/tree/main/examples/sandbox)
uses two Docker networks: the agent network has no route out, and the only
reachable services are the Jackline gateway (`8080`) and its egress proxy
(`3128`). The agent's model calls and shell network tool calls both go through
the gateway.

## 2. Lock down agent permissions

Keep one shared `jackline.toml` policy across repositories. In
[`examples/coding-agent/jackline.toml`](https://github.com/fakiolinho/jackline/blob/main/examples/coding-agent/jackline.toml):

```toml
[policy.coding]
allow_tools = ["run_shell", "read_file", "edit_file"]
allow_hosts = ["pypi.org", "files.pythonhosted.org", "github.com", "*.githubusercontent.com"]

[policy.coding.tool.run_shell]
shell = { command = "command", allow = ["read_only", "write", "execute"], approve = ["network"] }

[policy.coding.tool.edit_file]
requires_trusted = true
otherwise = "approve"
```

The gateway reads each shell command before the client sees it. `destructive`
and `unknown` parts are refused; `approve` classes are held for a configured
human approval webhook or admin decision. With `approve = ["network"]`,
`pip install`, `npm install`, `git push` and `curl` require a human, while
ordinary edits and tests run normally. `read_only`, `write`, `execute` can be
narrowed further per repository. Passing `execute` knowingly matters: it runs
code the gateway cannot read, so containment still depends on the sandbox.

The egress proxy enforces `allow_hosts` for connections the agent makes
itself, and journals each attempt.

## 3. Kill static secrets on laptops

This layer is mostly outside Jackline: move SSH/signing keys behind hardware
keys or Touch ID, and replace long-lived production tokens in local env files
with short-lived SSO sessions. In the sandbox, the gateway holds the provider
key server-side; the agent gets only a scoped gateway key. Jackline helps by:

- storing hashes (not prompt/output text) by default and redacting stored
  payloads in `full`/`hashed` modes;
- classifying shell reads of `~/.ssh`, `.env`, cloud credentials and similar
  paths as `destructive`;
- scoping gateway keys to a budget path, with approval and kill-switch
  controls if one leaks;
- minting short-lived scoped task keys through the admin API
  (`jackline-gateway keys issue --scope agents/task:1 --run task-1 --ttl-seconds 3600`)
  so agents never need a long-lived gateway key, and revoking them when the
  task ends.

## 4. Watch outbound traffic and unknown binaries

Use the gateway's egress proxy as the sandbox's only route out, and export
`[otel]` / Prometheus metrics to alert on unexpected hosts, blocked shell
classes and budget refusals. The shell reader refuses unlisted commands as
`unknown` and can require approval for `execute` and `network` parts. On
developer laptops, complement this with an OS egress firewall (Little Snitch,
LuLu, etc.) and binary authorization (for example Santa on macOS) so an agent
cannot silently install or run an unapproved binary outside the container.

## What Jackline does not replace

Jackline is an in-path kernel and gateway, not an OS sandbox, endpoint firewall,
hardware-key store or MDM. It does not stop code that bypasses it; use the
library `jl.strict()` only as a best-effort warning rail, and rely on the
container + gateway network boundary for isolation.
