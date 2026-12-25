# Policy rules reference

The three policy rules, their parameters, exact semantics, what each produces, and their edge cases.

A policy is a list of rules, `jl.Policy([...])`, passed to `jl.start(policy=...)`. The Rust kernel evaluates it on every **tool call** (not on LLM calls, and not on `now`/`random`/`uuid`). For the ideas behind labels and policy, see [concepts/labels-and-policy.md](../concepts/labels-and-policy.md); for worked examples, see [guides/policy-recipes.md](../guides/policy-recipes.md).

## What a rule sees

For each tool call, the kernel builds three things from the call and the labels:

| Input | How it is computed |
|---|---|
| **Tool name** | The tool's `name` (`@jl.tool(name=...)`, default the function name; MCP tools are `mcp:<server>/<tool>`). |
| **Call label** | The run's (or sub-run's) context label: everything its code has revealed. For a call a model proposed inside `run.agent`, the context label joined with the label of that model's output. |
| **Argument labels** | One per top-level keyword argument. An argument that is an unmodified handle (or a field of one) keeps that handle's label. Any other value, including a constant or a dict/list containing handles, gets the call label joined with the labels of every handle nested inside it. |

A label has an integrity (`trusted`, `untrusted_typed` or `untrusted`), readers (`public` or a set of principals; empty means private), tags and sources. Rules read nothing else: no outside state and no argument values, except the destination argument of `no_flow`. This keeps policies pure and replayable.

## How rules combine

1. Every rule is evaluated; each one that fires produces one or more **findings**: `{"rule", "rule_index", "why"}`.
2. The strictest outcome wins: if any finding says *refuse*, the call is refused (findings that asked for approval are dropped). Otherwise, if any finding says *approve*, a human is asked. Otherwise the call is allowed.
3. A capability that requires approval (`cap.requiring_approval()`) adds its own finding, `approval=required`, to the approval findings.

Before the policy runs, the kernel has already checked the deadline and the capability (`CapabilityError`, `ManifestChanged`). After it, the call's worst-case cost is reserved; a call that needs a human has its budget reserved before the human is asked.

### What "ask a human" turns into

| Situation | Result | Exception |
|---|---|---|
| No `approver` passed to `jl.start` or `jl.resume` | Refused, code `approval_required` | `ApprovalRequired` |
| `Budget(approvals=n)` already used up | Refused, code `budget`, `dimension="approvals"` | `BudgetExceeded` |
| Approver returns `jl.approve()` in time | The call runs | — |
| Approver returns `jl.deny()` | Refused, code `approval_denied` | `ApprovalDenied` |
| Decision arrives after `approval_ttl` | Refused, code `approval_expired` | `ApprovalExpired` |
| Approver returns `jl.pause()` | The run stops with `status="paused"` | — |

Approving is a one-time exception for that call. It doesn't change any label: the call's result is still labelled from its (untrusted) context.

### What a refusal looks like

A refusal raises `PolicyViolation` (code `policy`) in the agent. Its `message` names the tool and lists every finding:

```text
refused by policy: `refund`
  - requires_trusted(refund): the decision to call `refund` was made in an untrusted context (untrusted, private, from search@root#0)
```

`exc.findings` holds the same findings as dicts, and `exc.explain()` adds a hint on how to allow the call. A model in `run.agent` is told only `Refused by policy: that action isn't allowed in this context. Don't retry it in another form.`, never the arguments. The refusal is journaled as a `refused` entry and replays identically.

### Tool-name and selector patterns

Tool names in rules, and `tool.arg` selectors in `no_flow`, are glob patterns where `*` matches any run of characters (including `.` and `/`) and everything else matches literally. Matching is case-sensitive and covers the whole name.

| Pattern | Matches | Doesn't match |
|---|---|---|
| `delete_*` | `delete_user` | `undelete_user` |
| `send_email.*` | `send_email.to`, `send_email.body` | `send_email` |
| `http_*.*` | `http_post.url` | `http.url` |
| `mcp:github/*` | `mcp:github/create_issue` | `mcp:gitlab/x` |
| `*` | everything | |

---

## `requires_trusted`

```python
jl.requires_trusted(*tools: str, args: list[str] | None = None,
                    otherwise: Literal["refuse", "approve"] = "refuse",
                    allow_untrusted_typed: bool = False) -> dict
```

The call, or with `args` these arguments, must be trusted, so injected text can't trigger or parameterise it.

| Parameter | Meaning |
|---|---|
| `*tools` | Tool-name patterns the rule applies to. |
| `args` | `None`: check the **call label**. A list of argument names: check **those arguments' labels** instead (the call label is then not checked by this rule). |
| `otherwise` | What to do when the check fails: `"refuse"` (default) or `"approve"` (ask a human). |
| `allow_untrusted_typed` | Accept `untrusted_typed` (constrained fields from quarantined extraction) as satisfying the check. Default `false`. Raw `untrusted` is still refused. |

**Fires when**

- without `args`: the call label isn't trusted (and isn't `untrusted_typed` when `allow_untrusted_typed=True`). One finding: ``the decision to call `T` was made in an untrusted context (<label>)`` (or `untrusted_typed context`).
- with `args`: any listed argument is present and its label isn't trusted (and isn't `untrusted_typed` when allowed). One finding per such argument: ``argument `a` is untrusted (<label>)`` (or `untrusted_typed`).

**Edge cases**

- An argument named in `args` but not passed to the call is not checked, so the rule doesn't fire for it. Use a capability constraint (for example `jl.equals(...)` or `jl.at_most(...)`) if the argument must be present.
- Only integrity is checked. Readers and tags don't matter here; use `no_flow` for those.
- A constant argument (not a handle) gets the call label, so in an untrusted context the args form also fires for constants. To pass a trusted value from an untrusted context, pass a trusted handle unmodified (for example `order.total`, not `float(...)` of a revealed value), or endorse it first.
- Combine both forms to mean "ask a human if the context is untrusted, but never accept untrusted amounts":

```python
jl.Policy([
    jl.requires_trusted("issue_refund", otherwise="approve"),
    jl.requires_trusted("issue_refund", args=["amount", "order_id"]),
])
```

With this policy, a refund with an untrusted `amount` is refused even if a human would approve it, because refuse beats approve.

**Produces**: `PolicyViolation` (code `policy`) with `otherwise="refuse"`; an approval request (or `ApprovalRequired`) with `otherwise="approve"`.

**Exported form**: `{"rule": "requires_trusted", "tools": [...], "args": [...] | null, "otherwise": "refuse" | "approve", "allow_untrusted_typed": true?}`. Described in findings as `requires_trusted(T)`, `requires_trusted(T, args=[a, b])`, with `, otherwise=approve` and `, allow_untrusted_typed` appended when set.

---

## `no_flow`

```python
jl.no_flow(tags: str, into: list[str], destination: str | None = None) -> dict
```

Values tagged `tags` may not flow into the arguments selected by `into`, unless the value of the `destination` argument is one of the value's permitted readers.

| Parameter | Meaning |
|---|---|
| `tags` | One tag pattern, for example `"secret:*"` or `"pii"`. |
| `into` | `tool.arg` selector patterns, for example `["send_email.body", "http_*.*"]`. |
| `destination` | Optional: the name of the argument that says where the data is going (for example `"to"`). |

**Fires when**, for each argument whose `tool.arg` selector matches `into`, and for each tag on that argument's label that matches `tags`:

- there is no `destination`, or
- the destination argument is missing or not a string, or
- the argument's label has `readers` set to a list of principals that doesn't include the destination's value.

One finding per (argument, tag): ``argument `body` carries `secret:payroll` data (<label>), which may not flow into `send_email.body` for `eve@evil.net` ``.

Real output, with `jl.no_flow("secret:*", into=["send_email.*"], destination="to")` and a body labelled `trusted(readers=jl.readers.only("alice@corp.com"), tags=["secret:payroll"])`:

```text
refused by policy: `send_email`
  - no_flow(tags=secret:*, into=[send_email.*], unless `to` is a reader): argument `body` carries `secret:payroll` data (trusted, readers: alice@corp.com, tags: secret:payroll, from get_doc@root#0), which may not flow into `send_email.body` for `eve@evil.net`
```

The same call with `to="alice@corp.com"` is allowed.

**Edge cases**

- Integrity doesn't matter: trusted secrets are blocked just like untrusted ones.
- A value with `readers` public and a matching tag passes whenever `destination` is set and the destination argument is a string (public allows every destination), but is always refused when `destination` isn't set.
- Tags travel through the context. If your code reveals a tagged value, the context label gains the tag, and every later argument that isn't a handle carries it. Sending even a constant into a selected argument is then refused unless the destination is a reader. Declassify instead of revealing when you can.
- A handle nested inside a dict or list argument still counts: the whole argument carries its tags.
- `run.declassify(handle, to=..., reason=...)` returns a handle with new readers and **no tags**, which `no_flow` lets through. It is journaled.
- `no_flow` always refuses; it has no `otherwise="approve"` option.
- The destination check compares the argument's string value to reader names exactly. Normalise addresses (case, whitespace) in your tool or with a constraint.

**Produces**: `PolicyViolation` (code `policy`).

**Exported form**: `{"rule": "no_flow", "tags": "...", "into": [...], "destination_arg": "..." | null}`. Note the key is `destination_arg` in the exported form and `destination` in the Python builder.

---

## `approve_if_untrusted`

```python
jl.approve_if_untrusted(*tools: str) -> dict
```

Calls to these tools from an untrusted context need a human's approval.

| Parameter | Meaning |
|---|---|
| `*tools` | Tool-name patterns. |

**Fires when** the call label is untrusted. One finding: ``` `T` was called in an untrusted context (<label>)```.

**Edge cases**

- Only the call label is checked, not the arguments. It is equivalent to `requires_trusted(*tools, otherwise="approve")`, with a different finding text.
- A rule that refuses the same call wins over it.

**Produces**: an approval request, or `ApprovalRequired` (code `approval_required`) when no approver is configured.

**Exported form**: `{"rule": "approve_if_untrusted", "tools": [...]}`.

---

## Provenance helpers (`document`, `source_tag`, `block_source`)

```python
jl.source_tag(source: str) -> str
jl.document(source: str, *, trust: "trusted" | "untrusted" = "untrusted", readers=None, tags=(), independent_of_args=False) -> LabelSpec
jl.block_source(source: str, into: list[str], destination: str | None = None) -> dict
```

`source_tag` normalizes `"wiki.internal"` or `"source:wiki.internal"` to
`"source:wiki.internal"`. `document` builds the tool output label with that
provenance tag plus the requested integrity and readers, so policies can treat
allow-listed sources as trusted and external sources as untrusted.
`block_source` builds a `no_flow` rule for the source tag pattern. TypeScript
equivalents are `sourceTag`, `document(source, { trust, readers, tags })` and
`blockSource(source, { into, destination })`. See
[Safe RAG context](../guides/rag-context.md).

## Validation, export and review

- Rules are plain dicts. They are validated when the run starts: an unknown `rule` or `otherwise` value raises `ValueError` from `jl.start`, for example ``invalid policy: unknown variant `bogus`, expected one of `requires_trusted`, `no_flow`, `approve_if_untrusted` ``.
- The policy is recorded in the `run_started` entry, so a replay uses the recorded policy, not the current one.
- `policy.export("policy.yaml")` writes it for review; `jl.Policy.load(...)` reads it back identically. Exported YAML:

```yaml
rules:
- rule: requires_trusted
  tools:
  - refund
  args:
  - amount
  otherwise: approve
- rule: no_flow
  tags: secret:*
  into:
  - send_*.body
  destination_arg: null
- rule: approve_if_untrusted
  tools:
  - send_*
```

## Things the rules don't do

- **Rules don't constrain argument values.** Use capability constraints (`cap.narrow(args={"amount": jl.at_most(200)})`) for "at most 200" or "only this account".
- **Rules don't see branches in your code.** That is what the context label is for: once your code reveals untrusted data, every later call is untrusted.
- **There is no escape-hatch rule written in Python.** The rule language is the three rules above.
- **Implicit flows aren't covered.** Whether a call happens, how often and in what order can still depend on secret or untrusted data. See the [security model](../security-model.md).
