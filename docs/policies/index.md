# Policies

Jackline checks policy on every tool call before the effect runs. The same ideas (labels, trust, exact-call approval, refusals) appear in two places:

- **Library policies** in Python and TypeScript runs (`jl.Policy([...])`). Use these when your agent code calls tools through `run.call`, `run.agent` or `jl.poppy`.
- **Gateway policies** in `jackline.toml`. Use these when an existing agent framework calls a model through `jackline-gateway` and the gateway gates the tool calls the model proposes.

The two layers share the same native policy concepts, but they are configured differently. Pick the layer where the call is mediated; use both when some calls go through the library and others enter through the gateway.

## Which policy layer?

| You are... | Use | Where to start |
|---|---|---|
| Running a Python or TypeScript agent with `run.call` | Library `jl.Policy` rules, capabilities and approvals | [Policy recipes](../guides/policy-recipes.md) and [Policy rules reference](../reference/policy-rules.md) |
| Running LangGraph, Strands, Laravel, an OpenAI/Anthropic SDK or any HTTP model client | Gateway native TOML policy | [Writing gateway policies](../guides/policy.md) and the [Gateway guide](../guides/gateway.md) |
| Labeling untrusted and secret data | Both layers use labels; start with the library model | [Labels and policy](../concepts/labels-and-policy.md) |
| Limiting which tool, argument or context may run | Policy rules: `requires_trusted`, `no_flow`, `approve_if_untrusted`, or gateway `allow_tools`, `args`, `output_label`, `requires_trusted`, `no_flow`, `shell` | [Labels and policy](../concepts/labels-and-policy.md) and [Writing gateway policies](../guides/policy.md) |
| Constraining one tool in code or asking a human about the exact call | [Capabilities](../concepts/capabilities.md) and [Approvals](../concepts/approvals.md) | [Policy recipes](../guides/policy-recipes.md) |
| Capping spend, steps and time | [Budgets](../concepts/budgets.md), separate from policy | [Budgets](../concepts/budgets.md) |

## What policy decides

A policy answers four questions about a tool call:

1. **Is this tool allowed?** Gateway `allow_tools` / `deny_unlisted`; library capabilities and rule patterns.
2. **Are the arguments acceptable?** Gateway `args` constraints; library capability constraints such as `at_most`, `one_of` and `max_calls`.
3. **Is the context safe for this action?** Labels and rules such as `requires_trusted` and `no_flow` prevent untrusted or secret data from causing or parameterizing consequential calls.
4. **Should a person decide?** `otherwise="approve"` on `requires_trusted`, `approve_if_untrusted`, or a capability requiring approval. Decisions cover one exact call and expire.

Budgets are checked alongside policy but live in their own configuration, because they also apply to model calls when no tool is involved.

## Gateway: one native TOML model

The gateway has one policy model, native TOML. There is no Cedar or Dogwood policy language to learn or keep in sync. A complete gateway policy looks like this:

```toml
default_policy = "support"

[policy.support]
allow_tools = ["search_documents", "get_order", "refund_order"]
no_flow = [["secret:customer", "send_email"]]

[policy.support.tool.search_documents]
output_label = "untrusted"

[policy.support.tool.refund_order]
requires_trusted = true
# otherwise = "approve"   # hold the exact call for an approval webhook instead of refusing
args.amount = { at_most = 100, required = true }
```

See [Writing gateway policies](../guides/policy.md) for the complete annotated policy, shell command classes, history handling, shadow mode and approval webhooks. See the [Dogwood interop decision](../spec/dogwood-interop.md) for why Jackline keeps one native policy model.

## Library: declarative rules in code

A library policy is a list of rules passed to `jl.start`:

```python
policy = jl.Policy([
    jl.requires_trusted("issue_refund", otherwise="approve"),
    jl.requires_trusted("issue_refund", args=["amount", "order_id"]),
    jl.no_flow("secret:*", ["send_email.body"]),
])
```

- **`requires_trusted`** refuses or asks a human when an untrusted context or argument would cause the call.
- **`no_flow`** stops values with matching tags from entering the selected tool arguments.
- **`approve_if_untrusted`** asks a human when the context is untrusted instead of refusing.

Rules are pure and replayable: they read only the tool name and labels, and all rules are evaluated with the strictest outcome winning (refuse, then approve, then allow). See the [Policy rules reference](../reference/policy-rules.md) for exact semantics and [Policy recipes](../guides/policy-recipes.md) for runnable examples.

## Related controls

- **[Labels and policy](../concepts/labels-and-policy.md):** how labels follow values, why `reveal()` taints a run, and why strict labels cost utility.
- **[Capabilities](../concepts/capabilities.md):** narrowing tools in code, separate from policy rules.
- **[Approvals](../concepts/approvals.md):** exact-call human decisions and approval budgets.
- **[Budgets](../concepts/budgets.md):** hard caps that apply to model and tool calls.
- **[Gateway guide](../guides/gateway.md):** mode, scopes, policy selection, journals and reports.
