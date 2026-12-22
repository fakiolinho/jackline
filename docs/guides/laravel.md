# Using Jackline with Laravel (`laravel/ai`)

[Laravel AI](https://laravel.com/docs/ai-sdk) works through `jackline-gateway` without leaving your app: point the provider's base URL at the gateway, give Laravel a gateway key instead of your provider key, and put the safety policy in `jackline.toml`. Streaming, tool calls, tool-call refusals, budgets and approvals were tested with `laravel/ai` **1.5.0** on Laravel 13 (see [`examples/frameworks/php`](https://github.com/fakiolinho/jackline/tree/main/examples/frameworks/php); the quickstart is in [`examples/quickstarts/laravel`](https://github.com/fakiolinho/jackline/tree/main/examples/quickstarts/laravel)).

## 1. Run the gateway

Run it locally (binary or container), or point at a shared deployment. Keep the **real provider key in the gateway's environment**, not in Laravel:

```bash
export OPENAI_API_KEY=sk-proj-...       # real provider key, used only by the gateway
export GATEWAY_KEY=gw-laravel-local     # a gateway key for the Laravel app
jackline-gateway serve --config jackline.toml
```

Minimal gateway config for Laravel:

```toml
listen = "127.0.0.1:18080"
mode = "enforce"
journal = "jackline.db"
default_policy = "support"

[upstream]
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"

[auth]
keys = [{ env = "GATEWAY_KEY", scope = "laravel/app" }]

[policy.support]
allow_tools = ["search_documents", "refund_order"]

[policy.support.tool.search_documents]
output_label = "untrusted"

[policy.support.tool.refund_order]
requires_trusted = true
# To ask a human instead of refusing:
# otherwise = "approve"
# args.amount = { at_most = 100, required = true }
# [approvals]
# webhook_url = "http://127.0.0.1:18999/approve"
# timeout_seconds = 60

[prices."gpt-5.4-mini"]
input = 0.75
cached_input = 0.075
output = 4.50
```

For Anthropic add `[anthropic]` with `base_url = "https://api.anthropic.com/v1"` and `api_key_env = "ANTHROPIC_API_KEY"`. For Gemini add `[gemini]`. For Amazon Bedrock add `[bedrock]` if your driver uses the Converse API.

## 2. Point Laravel AI at the gateway

In the Laravel app's `.env`:

```bash
OPENAI_URL=http://127.0.0.1:18080/v1
OPENAI_API_KEY=gw-laravel-local
OPENAI_STORE=false

# If you use Anthropic or Gemini:
# ANTHROPIC_URL=http://127.0.0.1:18080/v1
# ANTHROPIC_API_KEY=gw-laravel-local
# GEMINI_URL=http://127.0.0.1:18080/v1beta
# GEMINI_API_KEY=gw-laravel-local
```

Important:

- `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` / `GEMINI_API_KEY` in Laravel are **gateway keys**, not provider keys. The provider key stays in the gateway.
- **Stored responses:** Laravel AI stores Responses API runs and continues with `previous_response_id` by default. The gateway resolves the previous response and its chain from its journal (same scope), so tool results keep their labels (for example `secret:customer`), stored labels carry forward and the reservation includes the stored input bound. With `strict_history`, a previous response the gateway didn't record counts as `untrusted` and appears in `report --run`. `OPENAI_STORE=false` makes Laravel send the full history each turn instead; use it if the continuation may go through a different gateway that doesn't share the journal.
- If your app also uses `openai-php/laravel`, set `OPENAI_BASE_URL=http://127.0.0.1:18080/v1` and point its key at the gateway too; otherwise that client bypasses the gateway.

Clear config cache after changing `.env`:

```bash
php artisan config:clear
```

## 3. Add the agent and tools

No Jackline package is needed in Laravel. The tool names in PHP are what the gateway policy sees:

```php
<?php

namespace App\Ai\Agents;

use App\Ai\Tools\RefundOrder;
use App\Ai\Tools\SearchDocuments;
use Laravel\Ai\Attributes\MaxSteps;
use Laravel\Ai\Attributes\MaxTokens;
use Laravel\Ai\Contracts\Agent;
use Laravel\Ai\Contracts\HasTools;
use Laravel\Ai\Promptable;
use Stringable;

#[MaxSteps(5)]
#[MaxTokens(1024)]
class SupportAgent implements Agent, HasTools
{
    use Promptable;

    public function instructions(): Stringable|string
    {
        return 'Help with orders.';
    }

    public function tools(): iterable
    {
        return [new SearchDocuments, new RefundOrder];
    }
}
```

A tool is a normal `Laravel\Ai\Contracts\Tool` class with a stable `name()`. See [`examples/quickstarts/laravel/app/Ai`](https://github.com/fakiolinho/jackline/tree/main/examples/quickstarts/laravel/app/Ai) and [`examples/frameworks/php/app/Ai`](https://github.com/fakiolinho/jackline/tree/main/examples/frameworks/php/app/Ai) for complete `SearchDocuments` and `RefundOrder` implementations. Keep the destructive work inside the tool handler; the gateway's `allow_tools` is your grant list and `requires_trusted` stops a refund whose decision came from untrusted search text.

## 4. Send scope and run headers per turn

`laravel/ai` keeps a provider object after first use, so changing `config('ai.providers.openai.headers')` between turns has no effect after the first request. Use a global HTTP middleware limited to the gateway host:

```php
// app/Support/JacklineContext.php
namespace App\Support;

final class JacklineContext
{
    public static string $scope = 'laravel/app';
    public static ?string $run = null;

    /** Run a callback with a scope and run for all gateway requests it makes. */
    public static function forTurn(string $scope, string $run, callable $callback): mixed
    {
        $old = [self::$scope, self::$run];
        self::$scope = $scope;
        self::$run = $run;
        try {
            return $callback();
        } finally {
            [self::$scope, self::$run] = $old;
        }
    }

    public static function headers(): array
    {
        $headers = ['X-Jackline-Scope' => self::$scope];
        if (self::$run) {
            $headers['X-Jackline-Run'] = self::$run;
        }
        return $headers;
    }
}
```

```php
// app/Providers/AppServiceProvider.php (boot)
use App\Support\JacklineContext;
use Illuminate\Support\Facades\Http;

Http::globalRequestMiddleware(function ($request) {
    $uris = collect(config('ai.providers'))
        ->pluck('url')
        ->filter(fn ($url) => is_string($url) && $url !== '');

    if ($uris->contains(fn ($url) => str_starts_with((string) $request->getUri(), rtrim(preg_replace('#/v1.*$#', '', $url), '/')))) {
        foreach (JacklineContext::headers() as $name => $value) {
            $request = $request->withHeader($name, $value);
        }
    }
    return $request;
});
```

Use stable pseudonymous scopes (tenant/user/conversation IDs) and a run ID per conversation turn. Never put emails, tokens or personal data in the scope/run header; use hashed IDs or internal IDs. With a scoped key in `[auth.keys]` you can omit `X-Jackline-Scope` and only send `X-Jackline-Run`.

Example turn:

```php
use App\Ai\Agents\SupportAgent;
use App\Support\JacklineContext;

$text = JacklineContext::forTurn(
    'laravel/tenant:42/user:99/conv:abc',
    'conv-abc-turn-7',
    fn () => (string) (new SupportAgent)->prompt('Look up our policy and refund ORD-1 for 50 EUR.', model: 'gpt-5.4-mini'),
);

// Streaming works the same way:
$text = '';
foreach ((new SupportAgent)->stream('Summarise this ticket.', model: 'gpt-5.4-mini') as $event) {
    $text .= $event->delta ?? '';
}
```

Put `JacklineContext::forTurn(...)` around background jobs/queues too, so every model call in a job shares its run.

## 5. Handle refusals and approvals

- **Tool refusals** (blocked tool, argument limit, untrusted context): by default the gateway replaces the tool call with refusal text in the model response. Laravel AI receives a normal assistant message; the tool handler never runs. The model can continue or explain the limit.
- **Budget refusals as HTTP errors:** Laravel AI raises `InsufficientCreditsException` for `402` and `RateLimitedException` for `429`. Check whether it came from Jackline before showing a generic credits/rate message:

    ```php
    use Laravel\Ai\Exceptions\InsufficientCreditsException;
    use Laravel\Ai\Exceptions\RateLimitedException;

    try {
        $text = (string) (new SupportAgent)->prompt($prompt);
    } catch (InsufficientCreditsException|RateLimitedException $e) {
        $error = $e->getPrevious()?->response?->json('error');
        if (str_starts_with($error['type'] ?? '', 'jackline_')) {
            // $error['jackline']['scope'], ['limit'], ['run_id'] ...
        }
        throw $e;
    }
    ```

- **Budget stop as a message:** set `[refusals] budget = "message"` in the gateway config. Budget-refused calls then return a normal assistant reply starting with `[Jackline: this task reached ...]` instead of throwing, so queued/agent loops finish cleanly. Rate limits stay `429`.
- **Human approval:** add `otherwise = "approve"` on a `requires_trusted` tool and configure `[approvals] webhook_url` (or use the admin key and `jackline-gateway approvals list|approve|deny`). The Laravel HTTP request waits while the exact call is decided; no Laravel code changes. Approvals persist in the gateway journal, are single-use, and fail closed on timeout or wrong digest.

## 6. Journal, reports and observability

Everything is recorded by the gateway. Useful commands:

```bash
jackline-gateway report --config jackline.toml --since 1h --scope laravel/app --saves
jackline-gateway report --config jackline.toml --run conv-abc-turn-7      # rich timeline + attention
jackline-gateway verify --config jackline.toml
```

To see Laravel-triggered calls in Phoenix, Langfuse, LangSmith, Opik, Braintrust, Weave, LangWatch or any OTLP collector, add an `[otel]` section to the gateway config; use a preset such as `preset = "phoenix"` (see [Observability platforms and tracing](observability.md)). Laravel needs no PHP OpenTelemetry package because the gateway exports the LLM and tool spans.

## 7. Test locally without provider keys

The repository has two Laravel paths:

```bash
# One-command demo with a scripted provider and a fresh Laravel app:
examples/quickstarts/laravel/run.sh

# The framework suite (uses Laravel AI's streaming, stored/stateless Responses, Anthropic and Gemini):
examples/frameworks/php/setup.sh examples/frameworks/php/.app
JACKLINE_GATEWAY=target/debug/jackline-gateway python3 examples/frameworks/run.py laravel-ai
```

The quickstart copies the `SupportAgent`, tool classes and an Artisan command into a Laravel 13 app, starts the gateway against the scripted model, and verifies the `refund_order` tool never ran. Use it as the template for your own Laravel app, or keep your existing agent/tools and only copy the config, `.env` lines and middleware.

## Notes and limits

- **Stored responses:** supported when the same gateway journal recorded the previous response. `report --run` raises a `previous_response_unresolved` warning for a continuation the gateway cannot resolve; under `strict_history` it counts as untrusted.
- **Gemini:** Laravel AI's Gemini driver uses the Interactions API (`/v1beta/interactions`), which the gateway routes. Budgets, output caps, tool policy and labels work for JSON and streamed Gemini calls, including `function_call`/`function_result` steps.
- **Tool policy is at the HTTP boundary.** Laravel still runs the tools; Jackline blocks or approves the tool call before Laravel sees it. Do not let the same Laravel code call provider SDKs directly outside the configured providers, or it bypasses the gateway. For hard egress control run Laravel in a container whose only outbound path is the gateway/egress proxy.
- **Laravel queues:** set a fresh `X-Jackline-Run` per job turn; scope budgets per tenant/user/job so retries can't spend forever.
