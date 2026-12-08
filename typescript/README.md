# jackline

A safety line for AI agents: budgets, permissions, data-flow policy and a replayable journal.

## Install

```bash
npm install jackline
```

Node.js 20 or newer. The package is ESM only.

## Usage

From the [TypeScript quickstart](https://fakiolinho.github.io/jackline/typescript/#quickstart). The model is a scripted mock, so no API key is needed. Run it with `npx tsx`.

```ts
import * as jl from "jackline";

// A tool: a name, what repeating it would do, and a function of one arguments object.
const searchDocs = jl.tool(
  {
    name: "search_docs",
    description: "Search the product documentation.",
    effect: "read_only",
    parameters: { type: "object", properties: { query: { type: "string" } }, required: ["query"] },
  },
  async ({ query }: { query: string }) => [`To rotate a key, open Settings → Keys (${query}).`],
);

// A model that answers from a script: first it calls the tool, then it answers.
const model = jl.mock.model([jl.mock.toolCall("search_docs", { query: "rotate key" }), "Open Settings → Keys."], {
  priceAs: "claude-opus-5-5",
});

async function support(run: jl.Run, question: string): Promise<string> {
  const reply = await run.agent(model, question, { tools: [searchDocs], maxSteps: 5 });
  return run.reveal(reply.text);
}

const journal = jl.journal.memory();
const result = await jl.start(support, ["How do I rotate a key?"], {
  runId: "quickstart",
  journal,
  budget: { usd: 0.5, minutes: 2 },
});
console.log(result.status, result.value);
```

## Platforms

Linux x64 and arm64 (glibc), macOS arm64 and x64, Windows x64.

## Docs

- Documentation: https://fakiolinho.github.io/jackline/typescript/
- Source: https://github.com/fakiolinho/jackline
