// Gives own tools of OpenCode to the scripts of codemode: an MCP server on this computer, inside the process of OpenCode.
// The tools need this process, because they work with its sessions, logins and settings.
import { randomBytes, randomUUID } from "node:crypto";
import { createServer } from "node:http";
import { json } from "node:stream/consumers";
// OpenCode gives its plugins its own copy.
import { Schema } from "effect";

/** OpenCode names the session with it in each call of an MCP tool, and codemode sends it on. */
const SESSION = "ai.opencode/sessionID";
/** Without a byte for 5 minutes, Node gives up the answer, and a tool can take longer, such as one that makes a picture. */
const SIGN_OF_LIFE_MS = 60_000;

/**
 * `tools` returns the tools by the names for scripts. `callOf` returns the call of codemode that runs in a session: a tool
 * asks for permission and shows its work in the name of this call.
 */
export async function serveTools({ tools, callOf }) {
  const token = randomBytes(32).toString("hex");
  const running = new Map();

  const call = async ({ name, arguments: input = {}, _meta: meta = {} }, signal) => {
    const tool = tools().get(name);
    if (!tool) throw new Error(`OpenCode has no tool ${name} now.`);
    const caller = callOf(meta[SESSION]);
    if (!caller) throw new Error("OpenCode did not tell which of its sessions runs this script.");
    // OpenCode checks the input before this function, and not in it.
    const checked = await decoded(tool.input, input);
    return resultOf(await tool.execute(checked, { ...caller, id: `call_${randomUUID()}`, signal, progress: async () => {} }));
  };

  const methods = {
    initialize: ({ protocolVersion }) => ({
      protocolVersion,
      capabilities: { tools: {} },
      serverInfo: { name: "opencode", version: "1" },
    }),
    ping: () => ({}),
    "tools/list": () => ({ tools: [...tools()].map(([name, tool]) => described(name, tool)) }),
    "tools/call": async (params, key) => {
      const stop = new AbortController();
      running.set(key, stop);
      try {
        return await call(params, stop.signal);
      } catch (error) {
        return { content: [{ type: "text", text: error?.message || String(error) }], isError: true };
      } finally {
        running.delete(key);
      }
    },
  };

  const answer = async (request, response) => {
    if (request.headers.authorization !== `Bearer ${token}`) return void response.writeHead(403).end();
    if (request.method !== "POST") return void response.writeHead(405).end();
    const { id, method, params = {} } = await json(request);
    // Each client counts its requests from the same number.
    const client = request.headers["mcp-session-id"] ?? randomUUID();
    if (id === undefined) {
      if (method === "notifications/cancelled") running.get(`${client} ${params.requestId}`)?.abort();
      return void response.writeHead(202).end();
    }
    response.writeHead(200, { "content-type": "text/event-stream", "mcp-session-id": client });
    const showLife = () => response.write(":\n\n");
    showLife();
    const timer = setInterval(showLife, SIGN_OF_LIFE_MS);
    try {
      const run = methods[method];
      const reply = run
        ? { result: await run(params, `${client} ${id}`) }
        : { error: { code: -32601, message: `No method ${method}` } };
      response.write(`data: ${JSON.stringify({ jsonrpc: "2.0", id, ...reply })}\n\n`);
    } finally {
      clearInterval(timer);
      response.end();
    }
  };

  const server = createServer((request, response) => {
    answer(request, response).catch((error) => {
      if (!response.headersSent) response.writeHead(500);
      response.end(String(error?.message ?? error));
    });
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  server.unref();
  return {
    url: `http://127.0.0.1:${server.address().port}/mcp`,
    headers: { Authorization: `Bearer ${token}` },
    close: () => {
      server.close();
      server.closeAllConnections();
    },
  };
}

function described(name, { description, input, output }) {
  return { name, description, inputSchema: jsonSchema(input, "input"), ...(output && { outputSchema: jsonSchema(output, "output") }) };
}

/** A tool can have a schema of Effect, one of a library such as Zod, or a JSON schema. */
function jsonSchema(schema, side) {
  if (Schema.isSchema(schema)) {
    const { schema: root, definitions } = Schema.toJsonSchemaDocument(schema);
    const all = Object.keys(definitions).length > 0 ? { ...root, $defs: definitions } : root;
    // The schema of a tool without an input has no type.
    return side === "input" ? { ...all, type: "object" } : all;
  }
  if (!schema?.["~standard"]) return schema ?? { type: "object" };
  return schema["~standard"].jsonSchema?.[side]({ target: "draft-2020-12" }) ?? (side === "input" ? { type: "object" } : {});
}

async function decoded(schema, input) {
  if (Schema.isSchema(schema)) return Schema.decodeUnknownPromise(schema)(input);
  const check = schema?.["~standard"]?.validate;
  if (!check) return input;
  const { issues, value } = await check(input);
  if (issues) throw new Error(issues.map(({ message, path = [] }) => `${path.join(".")}: ${message}`).join("\n"));
  return value;
}

function resultOf({ output, content = [] }) {
  const blocks = typeof content === "string" ? [{ type: "text", text: content }] : content.map(blockOf);
  return { content: blocks, ...(output !== undefined && { structuredContent: output }) };
}

function blockOf(block) {
  if (block.type === "text") return block;
  const [, data] = /^data:[^,]*;base64,(.*)$/su.exec(block.uri) ?? [];
  if (data && block.mime.startsWith("image/")) return { type: "image", data, mimeType: block.mime };
  return { type: "text", text: block.uri };
}
