// The own tools of OpenCode in a script of codemode. A local server takes the place of the model, so a run costs nothing:
// CODEMODE=<path of the program> node crates/agent-host/scenarios/opencode-tools.mjs
import { once } from "node:events";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { json } from "node:stream/consumers";
import { equal, includes, pause } from "./checks.mjs";
import { putCodemode } from "./codemode.mjs";
import { Host } from "./host.mjs";
import { Talk, updateOf } from "./talk.mjs";

const PARENT = "app.circus/parentToolCallId";
/** Tools that codemode replaces, also under the names of the models of OpenAI. */
const REPLACED = ["read", "write", "edit", "patch", "apply_patch", "bash", "shell", "grep", "glob", "list", "execute", "cd"];

const CODEMODE = "axi_codemode";
const namesOf = ({ tools = [] }) => tools.map((tool) => tool.function.name);

const requests = [];
let script = "";
/** Calls codemode with the script, and says done when it has the result. */
const model = http.createServer(async (request, response) => {
  if (request.method === "GET") return void response.writeHead(200, { "content-type": "text/plain" }).end("a page for the script");
  const body = await json(request);
  const isAfterScript = body.messages.at(-1).role === "tool";
  // OpenCode also asks for a title, without tools.
  if (body.tools?.length) requests.push(body);
  const run = { index: 0, id: `call_${requests.length}`, type: "function", function: { name: CODEMODE, arguments: JSON.stringify({ code: script }) } };
  const isRun = namesOf(body).includes(CODEMODE) && !isAfterScript;
  const delta = isRun ? { role: "assistant", tool_calls: [run] } : { role: "assistant", content: "done" };
  const choices = [{ index: 0, delta, finish_reason: isRun ? "tool_calls" : "stop" }];
  response.writeHead(200, { "content-type": "text/event-stream" });
  response.end(`data: ${JSON.stringify({ id: "1", object: "chat.completion.chunk", created: 1, model: "test", choices })}\n\ndata: [DONE]\n\n`);
});
model.listen(0, "127.0.0.1");
await once(model, "listening");
const address = `http://127.0.0.1:${model.address().port}`;

const state = await mkdtemp(join(tmpdir(), "agent-host-"));
const home = join(state, "home");
const folder = join(home, "shop");
await mkdir(folder, { recursive: true });
await mkdir(join(home, ".config/opencode"), { recursive: true });
await writeFile(join(home, ".profile"), `export PATH='${process.env.PATH}'\n`);
await writeFile(
  join(home, ".config/opencode/opencode.json"),
  JSON.stringify({
    model: "test/test",
    providers: { test: { package: "@ai-sdk/openai-compatible", settings: { baseURL: `${address}/v1`, apiKey: "none" }, models: { test: {} } } },
  }),
);
await putCodemode(join(state, "agents"));

/** Runs the script in a new chat. Gives the names of the tools of the model, the result, and the calls that the chat shows. */
async function runScript(host, code) {
  script = code;
  requests.length = 0;
  const talk = new Talk(host, { id: "opencode", options: {} }, folder);
  await talk.open();
  const before = host.last;
  // The first request can leave before the servers of the agent are there.
  const isDone = () => requests.at(-1)?.messages.at(-1).role === "tool";
  for (let turn = 0; turn < 5 && !isDone(); turn++) {
    if (turn > 0) await pause(2);
    await talk.turn("Run the script.");
  }
  equal(isDone(), true);
  const updates = host.lines.filter(({ seq }) => seq > before).map(updateOf);
  const calls = updates.filter((update) => update?._meta?.[PARENT]);
  await host.stopAgent("opencode");
  return {
    tools: namesOf(requests.at(-1)),
    result: JSON.stringify(requests.at(-1).messages.at(-1).content),
    calls: JSON.stringify(calls),
  };
}

const scenarios = {
  "a script calls the own tools of OpenCode, and the model does not have them": async (host) => {
    const { tools, result, calls } = await runScript(
      host,
      `const page = await tools.opencode.webfetch({ url: "${address}/page", format: "text" });
      const wrong = await tools.opencode.webfetch({ url: 5 }).catch((error) => error.message);
      const { automations } = await tools.opencode.automation_list({});
      return [page.output, wrong, automations.length, await api("opencode")].join(" | ");`,
    );
    includes(result, "a page for the script | Expected string");
    includes(result, "generate_image");
    includes(calls, "webfetch");
    equal([...REPLACED, "webfetch", "websearch", "generate_image"].filter((name) => tools.includes(name)).join(), "");
    equal(["axi_codemode", "question", "subagent"].filter((name) => !tools.includes(name)).join(), "");
  },

  "without the server of the plugin, OpenCode works as before": async (host) => {
    await writeFile(join(state, "agents/opencode-codemode/opencode-tools.js"), 'throw new Error("broken on purpose");');
    const { tools, result } = await runScript(host, 'return "it works";');
    includes(result, "it works");
    equal(["axi_codemode", "webfetch", "websearch"].filter((name) => !tools.includes(name)).join(), "");
    equal([...REPLACED, "generate_image"].filter((name) => tools.includes(name)).join(), "");
  },
};

const host = new Host();
let failed = 0;
try {
  await host.start(state, { HOME: home, XDG_CONFIG_HOME: join(home, ".config"), XDG_DATA_HOME: join(home, "data"), HC_NO_PROGRAMS: "1" });
  await host.changeSettings({ codemode_agents: ["opencode"] });
  for (const [name, run] of Object.entries(scenarios)) {
    try {
      await run(host);
      console.log(`ok ${name}`);
    } catch (error) {
      failed += 1;
      console.log(`FAILED ${name}: ${error.message}`);
    }
  }
} finally {
  await host.close();
  model.closeAllConnections();
  model.close();
  await rm(state, { recursive: true, force: true });
}
process.exit(failed && 1);
