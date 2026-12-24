# Jackline for TypeScript

Jackline's TypeScript package gives Node.js agents the same guarantees as the Python library: hard budgets, capabilities, data-flow labels and policy, approvals bound to the exact call, a hash-chained journal with offline replay, and crash-safe resume. It runs the same Rust kernel, loaded as a native addon built with [napi-rs](https://napi.rs), and writes the same journal format, so the `jackline` CLI and the container image inspect journals written from TypeScript.

!!! warning "Early prototype"
    The TypeScript package is new. Its API follows the Python one but may change before 1.0. Not for production use.

The package is ESM only and needs **Node.js 20 or newer**. It is written in strict TypeScript and ships its own types. See [Versioning and support](../reference/versioning.md) for supported platforms, versioning and the deprecation policy.

## Install

Once it is published, Jackline installs from npmjs.org. npm picks the native addon for your platform from one of its optional packages (Linux x64 and arm64 with glibc, macOS arm64 and x64, Windows x64):

```bash
npm install jackline
```

Until then, and for development, install from source. You need [Rust](https://rustup.rs) (stable) and Node.js 20 or newer:

```bash
git clone https://github.com/fakiolinho/jackline.git
```

```bash
cd jackline/typescript
```

```bash
npm ci
```

```bash
npm run build
```

`npm run build` compiles the kernel into `native/jackline.<platform>.node` and the TypeScript into `dist/`. To use this build from another project, run `npm pack` here and `npm install` the resulting `jackline-<version>.tgz` there.

Check it works:

```bash
node -e "import('jackline').then((jl) => console.log('jackline', jl.version))"
```

The Anthropic adapter uses the official SDK, an optional peer dependency. Install it if you call Claude:

```bash
npm install @anthropic-ai/sdk
```

## Quickstart

An agent is an async function that gets a `Run` first. Everything that touches the outside world goes through it: tools, models, the clock and randomness. This one runs without an API key, using Jackline's scripted mock model:

```ts title="quickstart.ts"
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
console.log(`spent $${result.spent.usd?.toFixed(4)} in ${result.spent.steps} steps`);

// Replay it offline: the recorded answers come back, nothing is called.
const replayed = await jl.replay(support, "quickstart", { journal });
console.log("replayed:", replayed.value);
```

```text
completed Open Settings → Keys.
spent $0.0005 in 3 steps
replayed: Open Settings → Keys.
```

Run it with [tsx](https://tsx.is) (`npx tsx quickstart.ts`), or compile it with `tsc` first.

To use Claude instead of the mock, pass your own client to the adapter: `jl.models.anthropic(new Anthropic(), { model: "claude-opus-5-5" })` returns a model you can give to `run.llm` and `run.agent` in place of `model` above. See [Anthropic models](api.md#anthropic-models).

## Next

- [API](api.md): everything the package exports, and where it differs from Python.
- [Examples](examples.md): the four demos, ported from Python.
- The [concepts](../concepts/overview.md) and the [guarantee spec](../spec/guarantees.md) apply unchanged: the kernel is the same.
