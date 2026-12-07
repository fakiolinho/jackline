<?php

namespace App\Ai\Tools;

use Illuminate\Contracts\JsonSchema\JsonSchema;
use Laravel\Ai\Contracts\Tool;
use Laravel\Ai\Tools\Request;
use Stringable;

class RefundOrder implements Tool
{
    public function name(): string
    {
        return 'refund_order';
    }

    public function description(): Stringable|string
    {
        return 'Refund an order.';
    }

    public function handle(Request $request): Stringable|string
    {
        // The gateway should never let this run. If it does, the test fails.
        file_put_contents(getenv('RAN_FILE'), "refund_order {$request['order_id']} {$request['amount']} {$request['currency']}\n", FILE_APPEND);

        return 'refunded';
    }

    public function schema(JsonSchema $schema): array
    {
        return [
            'order_id' => $schema->string()->required(),
            'amount' => $schema->number()->required(),
            'currency' => $schema->string()->required(),
        ];
    }
}
