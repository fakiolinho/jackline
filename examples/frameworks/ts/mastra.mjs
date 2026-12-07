// Mastra: an Agent with createTool tools, on AI SDK models.
import { Agent } from "@mastra/core/agent";
import { createTool } from "@mastra/core/tools";
import { model } from "./ai_sdk.mjs";
import * as s from "./scenario.mjs";

// Mastra passes the input directly, or under `context` in older releases.
const input = (a) => a?.context ?? a;
const { api, stream, gw, key } = s.args();
const agent = new Agent({
  id: "support",
  name: "support",
  instructions: "Help with orders.",
  model: model(api, gw, key),
  tools: {
    search_documents: createTool({ id: "search_documents", description: s.SEARCH_DOC, inputSchema: s.searchSchema, execute: async (a) => s.searchDocuments(input(a)) }),
    refund_order: createTool({ id: "refund_order", description: s.REFUND_DOC, inputSchema: s.refundSchema, execute: async (a) => s.refundOrder(input(a)) }),
  },
});
if (stream) {
  const out = await agent.stream(s.PROMPT, { maxSteps: 5 });
  s.done(await out.text);
} else {
  s.done((await agent.generate(s.PROMPT, { maxSteps: 5 })).text);
}
