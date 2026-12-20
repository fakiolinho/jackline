# Laravel quickstart

One command builds a fresh Laravel 13 app with `laravel/ai` 1.5.0 (Composer required), starts Jackline in front of a scripted local model, and proves an injected `refund_order` call is refused:

```bash
./run.sh
```

For your own Laravel app, follow the [Laravel guide](../../../docs/guides/laravel.md). In short:

1. Keep the provider key in the gateway; put the gateway key in Laravel's `.env`.
2. Set `OPENAI_URL=http://127.0.0.1:18080/v1`, `OPENAI_API_KEY=gw-...` and **`OPENAI_STORE=false`**. Anthropic/Gemini URLs follow `ANTHROPIC_URL`/`GEMINI_URL`.
3. Send `X-Jackline-Scope` and `X-Jackline-Run` with `Http::globalRequestMiddleware` (see the guide and `.env.example`).
4. Put your policy in `jackline.toml` (see `jackline.toml` here for the two-tool example).
5. Add `[otel] preset = "phoenix"` (or Langfuse, LangSmith, Opik, Braintrust, Weave, LangWatch) to see the same calls in an observability platform.

The complete agent and tool classes are in `app/Ai`; the Artisan command run by the demo is `routes/jackline.php`.
