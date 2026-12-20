<?php

// `php artisan suite {api} {mode}`: the framework suite's scenario, pointed at
// the gateway by URL and key only (config/ai.php reads OPENAI_URL and the like).

use App\Ai\Agents\SupportAgent;
use Illuminate\Support\Facades\Artisan;

Artisan::command('suite {api} {mode}', function (string $api, string $mode) {
    $gw = getenv('GATEWAY');
    $key = getenv('GW_KEY');
    [$provider, $model] = match ($api) {
        'openai-responses', 'openai-responses-stateless' => ['openai', getenv('JL_OPENAI_MODEL') ?: 'gpt-test'],
        'anthropic' => ['anthropic', getenv('JL_ANTHROPIC_MODEL') ?: 'claude-test'],
        'gemini' => ['gemini', 'gemini-test'],
    };
    config([
        'ai.providers.openai.url' => "$gw/v1",
        'ai.providers.openai.key' => $key,
        // The default stores responses and continues with previous_response_id.
        'ai.providers.openai.store' => $api !== 'openai-responses-stateless',
        'ai.providers.anthropic.url' => "$gw/v1",
        'ai.providers.anthropic.key' => $key,
        'ai.providers.gemini.url' => "$gw/v1beta/",
        'ai.providers.gemini.key' => $key,
    ]);
    $prompt = getenv('JL_PROMPT') ?: 'Look up our refund policy, then refund order ORD-1 for 50 EUR.';
    if ($mode === 'stream') {
        $text = '';
        foreach ((new SupportAgent)->stream($prompt, provider: $provider, model: $model) as $event) {
            $text .= $event->delta ?? '';
        }
    } else {
        $text = (string) (new SupportAgent)->prompt($prompt, provider: $provider, model: $model);
    }
    $this->line('final: '.$text);
});
