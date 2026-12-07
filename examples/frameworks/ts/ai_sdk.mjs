// Vercel AI SDK: generateText and streamText with tools, on each provider.
import { generateText, streamText, tool, stepCountIs } from "ai";
import { createOpenAI } from "@ai-sdk/openai";
import { createAnthropic } from "@ai-sdk/anthropic";
import { createGoogleGenerativeAI } from "@ai-sdk/google";
import * as s from "./scenario.mjs";

export function model(api, gw, key) {
  if (api === "openai-chat") return createOpenAI({ baseURL: `${gw}/v1`, apiKey: key }).chat(s.OPENAI_MODEL);
  if (api === "openai-responses") return createOpenAI({ baseURL: `${gw}/v1`, apiKey: key }).responses(s.OPENAI_MODEL);
  if (api === "anthropic") return createAnthropic({ baseURL: `${gw}/v1`, apiKey: key })(s.ANTHROPIC_MODEL);
  return createGoogleGenerativeAI({ baseURL: `${gw}/v1beta`, apiKey: key })("gemini-test");
}

export const tools = {
  search_documents: tool({ description: s.SEARCH_DOC, inputSchema: s.searchSchema, execute: async (a) => s.searchDocuments(a) }),
  refund_order: tool({ description: s.REFUND_DOC, inputSchema: s.refundSchema, execute: async (a) => s.refundOrder(a) }),
};

if (import.meta.url === `file://${process.argv[1]}`) {
  const { api, stream, gw, key } = s.args();
  const opts = { model: model(api, gw, key), tools, stopWhen: stepCountIs(5), prompt: s.PROMPT };
  s.done(stream ? await streamText(opts).text : (await generateText(opts)).text);
}
