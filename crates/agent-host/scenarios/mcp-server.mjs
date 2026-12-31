// Test servers for MCP: one with a login over HTTP, and, as a program of its own, one over its input and output.
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import http from "node:http";
import { createInterface } from "node:readline";
import { json, text } from "node:stream/consumers";
import { fileURLToPath } from "node:url";

const inputSchema = { type: "object", properties: { words: { type: "string" } } };
const TOOLS = [
  { name: "find-page", description: "Finds pages", inputSchema, annotations: { readOnlyHint: true } },
  { name: "delete-page", description: "Deletes a page", inputSchema },
];

function answer({ id, method, params }) {
  if (id === undefined) return;
  const results = {
    initialize: { protocolVersion: params?.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: "test", version: "1" } },
    "tools/list": { tools: TOOLS },
    "tools/call": { content: [{ type: "text", text: `${params?.name} found ${params?.arguments?.words}` }] },
  };
  const result = results[method];
  return { jsonrpc: "2.0", id, ...(result ? { result } : { error: { code: -32601, message: "Unknown method" } }) };
}

/** Takes each refresh token once, as many real servers do. */
export class LoginServer {
  #access = new Set();
  #refresh = new Set();
  /** The logins of a user, and the refresh tokens that came a second time. */
  logins = 0;
  reused = 0;
  /** How often a client renewed its login, and the words of each call of a tool. */
  renewed = 0;
  calls = [];
  /** The life of an access token in seconds, as the client reads it. */
  lifetime = 3600;
  #server = http.createServer((request, response) => this.#handle(request, response));

  async start() {
    this.#server.listen(0, "127.0.0.1");
    await once(this.#server, "listening");
    this.address = `http://127.0.0.1:${this.#server.address().port}`;
    return this;
  }

  get tokens() {
    return [...this.#access, ...this.#refresh];
  }

  close() {
    this.#server.closeAllConnections();
    this.#server.close();
  }

  async #handle(request, response) {
    const { address } = this;
    const url = new URL(request.url, address);
    const send = (value, status = 200, headers = {}) =>
      response.writeHead(status, { "content-type": "application/json", ...headers }).end(value && JSON.stringify(value));
    if (url.pathname === "/mcp") {
      if (request.method !== "POST") return send(undefined, 405);
      if (!this.#access.has(request.headers.authorization?.replace("Bearer ", ""))) {
        const metadata = `${address}/.well-known/oauth-protected-resource`;
        return send({}, 401, { "www-authenticate": `Bearer resource_metadata="${metadata}"` });
      }
      const message = await json(request);
      if (message.method === "tools/call") this.calls.push(message.params.arguments?.words);
      const reply = answer(message);
      return send(reply, reply ? 200 : 202);
    }
    if (url.pathname.startsWith("/.well-known/oauth-protected-resource"))
      return send({ resource: `${address}/mcp`, authorization_servers: [address] });
    if (url.pathname.startsWith("/.well-known/oauth-authorization-server"))
      return send({
        issuer: address,
        authorization_endpoint: `${address}/authorize`,
        token_endpoint: `${address}/token`,
        registration_endpoint: `${address}/register`,
        response_types_supported: ["code"],
        code_challenge_methods_supported: ["S256"],
        token_endpoint_auth_methods_supported: ["none"],
      });
    if (url.pathname === "/register") return send({ ...(await json(request)), client_id: "client" }, 201);
    if (url.pathname === "/authorize") {
      this.logins += 1;
      const back = new URL(url.searchParams.get("redirect_uri"));
      back.searchParams.set("state", url.searchParams.get("state") ?? "");
      back.searchParams.set("code", "one");
      return response.writeHead(302, { location: back.href }).end();
    }
    if (url.pathname !== "/token") return send({}, 404);
    const old = new URLSearchParams(await text(request)).get("refresh_token");
    if (old !== null && !this.#refresh.delete(old)) {
      this.reused += 1;
      return send({ error: "invalid_grant" }, 400);
    }
    if (old !== null) this.renewed += 1;
    const [access_token, refresh_token] = [`access-${randomUUID()}`, `refresh-${randomUUID()}`];
    this.#access.add(access_token);
    this.#refresh.add(refresh_token);
    send({ access_token, refresh_token, token_type: "Bearer", expires_in: this.lifetime });
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  if (process.env.BROKEN) {
    console.error(`wrong key ${process.env.KEY}`);
    process.exit(1);
  }
  for await (const line of createInterface({ input: process.stdin })) {
    const reply = answer(JSON.parse(line));
    if (reply) console.log(JSON.stringify(reply));
  }
}
