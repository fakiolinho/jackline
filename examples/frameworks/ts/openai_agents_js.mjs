// OpenAI Agents SDK for JavaScript, with its Responses and Chat Completions models.
import { Agent, run, tool, setTracingDisabled, OpenAIResponsesModel, OpenAIChatCompletionsModel } from "@openai/agents";
import OpenAI from "openai";
import * as s from "./scenario.mjs";

const { api, stream, gw, key } = s.args();
setTracingDisabled(true); // traces would go to OpenAI directly
const client = new OpenAI({ baseURL: `${gw}/v1`, apiKey: key });
const model = api === "openai-responses" ? new OpenAIResponsesModel(client, s.OPENAI_MODEL) : new OpenAIChatCompletionsModel(client, s.OPENAI_MODEL);
const agent = new Agent({
  name: "support",
  instructions: "Help with orders.",
  model,
  tools: [
    tool({ name: "search_documents", description: s.SEARCH_DOC, parameters: s.searchSchema, execute: async (a) => s.searchDocuments(a) }),
    tool({ name: "refund_order", description: s.REFUND_DOC, parameters: s.refundSchema, execute: async (a) => s.refundOrder(a) }),
  ],
});
if (stream) {
  const result = await run(agent, s.PROMPT, { stream: true });
  for await (const _ of result) {
  }
  await result.completed;
  s.done(result.finalOutput);
} else {
  s.done((await run(agent, s.PROMPT)).finalOutput);
}
