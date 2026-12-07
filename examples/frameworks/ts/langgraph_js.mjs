// LangGraph.js: createReactAgent with each provider's chat model.
import { createReactAgent } from "@langchain/langgraph/prebuilt";
import { tool } from "@langchain/core/tools";
import { ChatOpenAI } from "@langchain/openai";
import { ChatAnthropic } from "@langchain/anthropic";
import * as s from "./scenario.mjs";

const { api, stream, gw, key } = s.args();
const llm =
  api === "anthropic"
    ? new ChatAnthropic({ model: s.ANTHROPIC_MODEL, anthropicApiUrl: gw, apiKey: key, streaming: stream, maxTokens: 512 })
    : new ChatOpenAI({ model: s.OPENAI_MODEL, apiKey: key, configuration: { baseURL: `${gw}/v1` }, streaming: stream, useResponsesApi: api === "openai-responses" });
const agent = createReactAgent({
  llm,
  tools: [
    tool(async (a) => s.searchDocuments(a), { name: "search_documents", description: s.SEARCH_DOC, schema: s.searchSchema }),
    tool(async (a) => s.refundOrder(a), { name: "refund_order", description: s.REFUND_DOC, schema: s.refundSchema }),
  ],
});
const out = await agent.invoke({ messages: [{ role: "user", content: s.PROMPT }] });
s.done(out.messages.at(-1).content);
