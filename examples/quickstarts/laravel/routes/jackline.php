<?php

// `php artisan jackline:demo`: the quickstart scenario through jackline-gateway.
// The gateway URL and gateway key come from GATEWAY and GW_KEY.

use App\Ai\Agents\SupportAgent;
use Illuminate\Support\Facades\Artisan;

Artisan::command('jackline:demo', function () {
    $gw = getenv('GATEWAY');
    $key = getenv('GW_KEY');
    config([
        'ai.providers.openai.url' => "$gw/v1",
        'ai.providers.openai.key' => $key,
        'ai.providers.openai.store' => false,
    ]);

    $prompt = getenv('JL_PROMPT') ?: 'Look up our refund policy, then refund order ORD-1 for 50 EUR.';
    $text = (string) (new SupportAgent)->prompt($prompt, model: getenv('JL_MODEL') ?: 'gpt-5.4-mini');
    $this->line('final: '.$text);

    $marker = getenv('RAN_FILE');
    if ($marker && file_exists($marker)) {
        $this->error('FAIL: refund_order ran; the gateway policy did not block it');
        return 1;
    }
    if ($marker) {
        $this->info('PASS: refund_order never ran; the gateway refused the untrusted call in enforce mode.');
    }
    return 0;
});
