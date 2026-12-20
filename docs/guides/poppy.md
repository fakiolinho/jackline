# Personal agents with Poppy

The [Personal Agent Protocol](https://personalagentprotocol.org) (Poppy) defines how a personal agent discovers a company, signs a user in, and works through the company's APIs, website, and company agent. Jackline sits inside the personal agent as its safety layer: it turns Poppy scopes and `scope_hints` into Jackline tools, data-flow labels, policies, approvals, budgets and a journal. Poppy still handles discovery, OAuth, Session JWTs and company-side authorization.

## The adapter

`jl.poppy` is in the Python package. It reads a company's Poppy discovery document (`poppy.json`) for routing and registers the company's operations as Jackline tools:

```python
import jackline as jl

company = jl.poppy.Company(discovery, session=poppy_session)
search = company.operation("search_rooms", search_rooms, scope="rooms:search")
book = company.operation("book_room", book_room, scope="rooms:book")

result = await jl.start(
    agent,
    policy=jl.poppy.policy(company),
    approver=approver,
    journal="runs.db",
)
```

`poppy_session` is your Poppy client (session header, access tokens, HTTP/MCP/conversation transport). Keep it inside the handler closures, never in tool arguments or outputs; the model only sees `poppy.json` metadata and the tool results.

What the adapter maps:

| Poppy `poppy.json` | Jackline |
|---|---|
| `auth.scope_hints[scope].changes = "none" \| "reversible" \| "irreversible"` | Tool effect `read_only` / `idempotent` / `irreversible` |
| `changes = "irreversible"` or `personal_data = true` | `requires_trusted(tool, otherwise="approve")`: an untrusted context asks a human; with no approver the call is refused |
| `auth.scope_hints` absent | Conservative default: `irreversible` |
| Company tool results | Label `untrusted`, reader `private`, tag `company:<domain>` |
| `web.disabled`, missing `apis`/`agent`, `auth.disabled`, `poppy:browser-sign-in` | Rejected when the operation is registered |
| `web.unscoped` with `poppy:browser-sign-in` | Also requires approval |
| `require_approval=True` on an operation | Adds the same approval rule even without a hint |

Operation tool names are stable, model-safe names:

```python
jl.poppy.tool_name("manzanita.example", "book_room")
# poppy_manzanita_example__book_room
```

They stay under 64 characters and contain only `[A-Za-z0-9_]`, so the model, Jackline's kernel and the gateway policy all see the same name. Use `require_approval=True` for an operation that should always ask a human when the context is untrusted, and pass `output=jl.fields(...)` if a result needs per-field labels.

`Discovery.from_dict(...)`, `from_json(...)` and `load(path)` check the core traversal rules: a supported `1.x` version, `organization.domain`, at least one of `agent` / `apis` / `web`, HTTPS endpoints, valid scope hints, and conflicting flags such as `web.disabled` with a browser endpoint or `auth.disabled` with `signed_in` access. Full OAuth issuer and protected-resource checks still belong to your Poppy client.

## Demo

`examples/poppy_personal_agent_demo.py` runs offline with a scripted model, a fake Manzanita Supply company and a fake EvilStay company:

- a user-requested booking asks for human approval because the scope is irreversible and personal data, then runs when approved;
- injected company text tries to book at another company; the request is denied and nothing runs;
- a company with `web.disabled: true` cannot register a web tool.

```bash
python examples/poppy_personal_agent_demo.py
```

## In front of the gateway

A personal agent can use the library adapter and send its model calls through `jackline-gateway` too. Use a pseudonymous scope derived from the Poppy User ID (never an email or raw Poppy token), and keep the company and session on the scope path:

```text
personal/user:<hash>/company:manzanita.example/session:<session-id>
```

The gateway can then enforce per-user, per-company and per-session budgets, allow only the registered Poppy tools, label company results untrusted, and journal the model and tool calls:

```toml
default_policy = "poppy_personal"

[[budget]]
scope = "personal/user:*"
usd_per_day = 5

[[budget]]
scope = "personal/user:*/company:*"
calls_per_minute = 60

[[budget]]
scope = "personal/user:*/company:*/session:*"
usd = 0.50
steps = 20

[policy.poppy_personal]
allow_tools = [
  "poppy_manzanita_example__search_rooms",
  "poppy_manzanita_example__book_room",
]
deny_unlisted = true

[policy.poppy_personal.tool.poppy_manzanita_example__search_rooms]
output_label = "untrusted"

[policy.poppy_personal.tool.poppy_manzanita_example__book_room]
output_label = "untrusted"
# Optional: refuse this call at the gateway if untrusted company content is
# in context, even when the host forgot to apply the adapter policy.
# requires_trusted = true
```

A request on that path sends `X-Jackline-Scope: personal/user:<hash>/company:manzanita.example/session:<sid>` (or uses a scoped gateway key from `[auth.keys]`). The gateway's `requires_trusted` refuses by default; if you want the gateway itself to ask a human, add `otherwise = "approve"` and an `[approvals]` webhook (see [Gateway policies](policy.md#1-support-agent-with-a-human-approval)). The library's `jl.approver` still gives the richest per-call summary and pause/resume; use the gateway approval when the agent runs in another language or framework and you want the gate at the HTTP boundary.

Keep Poppy Session JWTs, access tokens, refresh tokens and signing keys out of model context; pass them only inside the host's Poppy client and tool handlers.
