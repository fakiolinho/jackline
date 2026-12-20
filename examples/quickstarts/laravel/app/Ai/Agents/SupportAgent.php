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
