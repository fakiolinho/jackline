/**
 * MCP servers as Jackline tools (spec G3).
 *
 * Each MCP tool becomes a Jackline tool whose manifest (name, description,
 * input schema) is pinned when granted. If the server later changes it,
 * calls are refused with `ManifestChanged` until the tool is granted again.
 * Output is untrusted by default, like any tool.
 *
 * Works with a `Client` from the official `@modelcontextprotocol/sdk`, or any
 * object with the same `listTools()` and `callTool()` methods.
 */

import type { LabelSpec } from "./policy.js";
import { Tool, type EffectClass } from "./run.js";

type Json = Record<string, unknown>;

/** The parts of an MCP client this adapter uses. */
export interface McpSession {
  listTools(): Promise<{ tools: { name: string; description?: string; inputSchema?: Json }[] }>;
  callTool(params: { name: string; arguments: Json }): Promise<{
    content?: { type: string; text?: string }[];
    isError?: boolean;
    structuredContent?: unknown;
  }>;
}

interface Manifest extends Json {
  name: string;
  description: string;
  input_schema: Json;
}

/** A connected MCP server. Use `server.tool(name)` to get a Jackline tool. */
export class Server {
  private manifests = new Map<string, Manifest>();

  constructor(
    readonly session: McpSession,
    readonly name: string,
  ) {}

  /**
   * Re-read the server's tool list (for example after a
   * `notifications/tools/list_changed` message).
   */
  async refresh(): Promise<void> {
    const listed = await this.session.listTools();
    this.manifests = new Map(
      listed.tools.map((t) => [
        t.name,
        { name: t.name, description: t.description ?? "", input_schema: t.inputSchema ?? {} },
      ]),
    );
  }

  /** A Jackline tool that calls `name` on this server. */
  tool(name: string, options: { effect?: EffectClass; output?: LabelSpec } = {}): Tool {
    const pinned = this.manifests.get(name);
    if (!pinned) throw new Error(`MCP server \`${this.name}\` has no tool \`${name}\``);
    return new Tool(
      {
        name: `mcp:${this.name}/${name}`,
        description: pinned.description,
        effect: options.effect ?? "irreversible",
        output: options.output,
        // A tool that disappeared can never match its pinned manifest.
        manifest: () => this.manifests.get(name) ?? { name, removed: true },
      },
      async (args) => {
        const result = await this.session.callTool({ name, arguments: args });
        const text = (result.content ?? [])
          .map((c) => c.text)
          .filter((t): t is string => t !== undefined)
          .join("\n");
        if (result.isError) throw new Error(text || `MCP tool \`${name}\` failed`);
        return result.structuredContent ?? text;
      },
    );
  }

  get toolNames(): string[] {
    return [...this.manifests.keys()].sort();
  }
}

/** Wrap an initialized MCP client and read its tool list. */
export async function connect(session: McpSession, name: string): Promise<Server> {
  const server = new Server(session, name);
  await server.refresh();
  return server;
}
