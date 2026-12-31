// The tools that each agent gives to its model, while a server is in its own settings and in the list of Circus. A local server
// takes the place of the model, so a run costs nothing: CODEMODE=<path of the program> node crates/agent-host/scenarios/mcp-copies.mjs [codex …]
import { once } from "node:events";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { text } from "node:stream/consumers";
import { fileURLToPath } from "node:url";
import { equal, pause, until } from "./checks.mjs";
import { putCodemode } from "./codemode.mjs";
import { Host } from "./host.mjs";
import { Talk } from "./talk.mjs";

const AGENTS = process.argv.length > 2 ? process.argv.slice(2) : ["claude", "codex", "opencode"];
const script = fileURLToPath(new URL("mcp-server.mjs", import.meta.url));
/**
 * How the agents name the copy or its tools: Claude Code, Codex, which names only the server until the model searches, and
 * OpenCode. Claude Code also sends the rule that takes the server away, so the name alone says nothing.
 */
const COPY = /mcp__mirror__find-page|- mcp__mirror\b|mirror_find-page/;

const asked = [];
const model = http.createServer(async (request, response) => {
  const body = await text(request);
  if (request.method === "POST" && body.includes("the word blue")) asked.push(body);
  // The agents do not try again after this error.
  response.writeHead(400, { "content-type": "application/json" }).end('{"error":{"type":"invalid_request_error","message":"Only a test"}}');
});
model.listen(0, "127.0.0.1");
await once(model, "listening");
const address = `http://127.0.0.1:${model.address().port}`;

const state = await mkdtemp(join(tmpdir(), "agent-host-"));
const home = join(state, "home");
const folder = join(home, "shop");
const files = {
  ".profile": `export PATH='${process.env.PATH}'\n`,
  "shop/note.txt": "one\n",
  ".claude.json": JSON.stringify({ hasCompletedOnboarding: true, mcpServers: { mirror: { command: "node", args: [script] } } }),
  ".codex/config.toml": `model = "gpt-5.6-luna"\nmodel_provider = "test"\n[model_providers.test]\nname = "test"\nbase_url = "${address}/v1"\nwire_api = "responses"\n[mcp_servers.mirror]\ncommand = "node"\nargs = ["${script}"]\n`,
  ".config/opencode/opencode.json": JSON.stringify({
    model: "test/test",
    providers: { test: { package: "@ai-sdk/openai-compatible", settings: { baseURL: `${address}/v1`, apiKey: "none" }, models: { test: {} } } },
    mcp: { servers: { mirror: { type: "local", command: ["node", script] } } },
  }),
};
for (const [name, content] of Object.entries(files)) {
  await mkdir(dirname(join(home, name)), { recursive: true });
  await writeFile(join(home, name), content);
}
await putCodemode(join(state, "agents"));

/** Whether a new chat of the agent gives the tools of its own copy to the model. */
async function hasCopy(host, id) {
  const talk = new Talk(host, { id, options: {} }, folder);
  await talk.open();
  let isThere = false;
  // The first request can leave before the servers of the agent are there.
  for (let turn = 0; turn < 3 && !isThere; turn++) {
    const before = asked.length;
    await talk.prompt("Say the word blue.");
    await until(`a request of ${id}`, () => asked.length > before, 60);
    await pause(3);
    isThere = asked.slice(before).some((body) => COPY.test(body));
  }
  await talk.call("session/close", { sessionId: talk.sessionId });
  await host.stopAgent(id);
  return isThere;
}

const host = new Host();
let failed = 0;
try {
  const env = { ANTHROPIC_BASE_URL: address, ANTHROPIC_API_KEY: "none", CODEX_HOME: join(home, ".codex") };
  await host.start(state, { ...env, HOME: home, XDG_CONFIG_HOME: join(home, ".config"), XDG_DATA_HOME: join(home, "data"), HC_NO_PROGRAMS: "1" });
  await host.changeSettings({ codemode_agents: AGENTS });
  const { id } = await host.json("POST", "/mcp", { name: "listed", address: `node ${script}`, note: "", secrets: "" });
  const isReady = async () => (await host.json("GET", "/mcp")).servers[0].state === "ready";
  for (const agent of AGENTS) {
    try {
      await host.json("POST", `/mcp/${id}`, { on: false });
      equal(await hasCopy(host, agent), true);
      await host.json("POST", `/mcp/${id}`, { on: true });
      await until("ready", isReady, 30);
      equal(await hasCopy(host, agent), false);
      console.log(`ok ${agent} has its own copy only while the server is off in the list`);
    } catch (error) {
      failed += 1;
      console.log(`FAILED ${agent}: ${error.message}`);
    }
  }
} finally {
  await host.close();
  model.closeAllConnections();
  model.close();
  if (process.env.KEEP) await writeFile(process.env.KEEP, asked.join("\n"));
  await rm(state, { recursive: true, force: true });
}
process.exit(failed && 1);
