# Coding-agent guardrails: four layers

This example is a starting configuration for the four layers that keep a
coding agent from turning a malicious issue comment into a breach.

1. **Sandbox where the agent executes.** Run the coding agent in a disposable
   container with only the repository mounted. Use the two-network layout in
   [`examples/sandbox`](../sandbox/): the agent has no route out except the
   Jackline gateway. Do not mount SSH keys, cloud credentials, browser profiles
   or host sockets into that container.
2. **Lock down permissions.** Share one `jackline.toml` across repositories.
   The gateway reads shell commands before they run: `destructive` and
   `unknown` commands (including `curl | sh` and `eval`) are blocked, and
   `approve = ["network"]` holds package installs, `git push` and outbound
   network commands for a human approval. `edit_file` uses `otherwise =
   "approve"`. The egress proxy allows only configured hosts and records every
   connection.
3. **Kill static secrets on laptops.** Jackline cannot move keys to Touch ID or
   hardware tokens; that belongs in your OS/secret manager. In the agent
   sandbox, keep no long-lived provider keys: the gateway holds `OPENAI_API_KEY`
   server-side, agents receive only a scoped gateway key, and the proxy
   credentials are per task. Use short-lived SSO tokens and rotate the gateway
   key. Jackline's journal stores hashes by default and redacts stored payloads;
   the shell classifier blocks reads of common secret paths (`~/.ssh`, `.env`,
   cloud credentials) as `destructive`.
4. **Watch outbound traffic and unknown binaries.** The gateway's egress proxy
   is the only network path for the sandbox and journals each connection. The
   shell reader blocks commands it cannot classify, so an unlisted binary is
   `unknown` rather than silently allowed. Export `[otel]` or gateway metrics
   for alerts, and pair this with an OS-level egress firewall and binary
   authorization (for example Little Snitch/LuLu and Santa on macOS) on laptops.

Copy and adapt `jackline.toml`, start it with
`jackline-gateway serve --config jackline.toml`, and run the agent inside the
sandbox from [`examples/sandbox/compose.yaml`](../sandbox/compose.yaml) with
`OPENAI_BASE_URL=http://gateway:8080/v1` and the proxy variables pointing at
`gateway:3128`.
