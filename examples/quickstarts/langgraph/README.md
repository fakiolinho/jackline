# LangGraph quickstart

One command runs a LangGraph agent with two tools through Jackline:

```bash
./run.sh          # no API key: scripted local model, refund blocked and journal verified
./run.sh --live   # real OpenAI model from .env (copy .env.example first)
```

The agent code (`agent.py`) imports no Jackline library; it only points `ChatOpenAI` at `GATEWAY_URL` and uses `GATEWAY_KEY`. The safety rules are in `jackline.toml`:

- `allow_tools` grants only `search_documents` and `refund_order`;
- `search_documents` is labelled `untrusted`;
- `refund_order` has `requires_trusted = true`, so the gateway replaces it with refusal text while untrusted search text is in context.

To ask a human instead of refusing, uncomment `otherwise = "approve"` and `[approvals]` in `jackline.toml` and start `python ../../approvals/webhook.py --port 18999 --decision prompt`. The framework waits while the exact call is decided; no agent code changes.
