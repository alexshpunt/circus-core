// The scripts of Codex on the engine of codemode. A local server takes the place of the model, so a run costs nothing:
// CODEMODE=<path of the program> node crates/agent-host/scenarios/codex-tools.mjs
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { json } from "node:stream/consumers";
import { equal, includes, pause } from "./checks.mjs";
import { putCodemode } from "./codemode.mjs";
import { Host } from "./host.mjs";
import { Talk, updateOf } from "./talk.mjs";

const PARENT = "app.circus/parentToolCallId";
/** Tools of Codex that codemode replaces. */
const REPLACED = ["shell", "shell_command", "exec_command", "write_stdin", "apply_patch", "view_image"];

const MESSAGE = "Run the script.";
const TASK_OF_HELPER = "Tell which functions a script has.";

/** Each request of a chat to the model. */
const requests = [];
/** Those of an agent that the agent of the chat started. */
const requestsOfHelper = [];
/** What the model answers, one item for each request. After them it says done. */
let steps = [];
const model = http.createServer(async (request, response) => {
  if (!request.url.endsWith("/responses")) return void response.writeHead(404).end("{}");
  const body = await json(request);
  // The titles of a chat and of its work come from the same model.
  const isOfChat = body.input.some((item) => item.role === "user" && item.content.some((part) => part.text === MESSAGE));
  if (isOfChat) requests.push(body);
  const isOfHelper = !isOfChat && JSON.stringify(body.input).includes(TASK_OF_HELPER);
  if (isOfHelper) requestsOfHelper.push(body);
  const id = randomUUID();
  const done = { type: "message", id: `message_${id}`, role: "assistant", content: [{ type: "output_text", text: "done" }] };
  const step = isOfChat ? steps.shift() : isOfHelper && requestsOfHelper.length === 1 && exec("return ALL_TOOLS.map((tool) => tool.name);");
  const item = step ? step(`call_${id}`) : done;
  const usage = { input_tokens: 1, output_tokens: 1, total_tokens: 2 };
  response.writeHead(200, { "content-type": "text/event-stream" });
  for (const event of [
    { type: "response.created", response: { id } },
    { type: "response.output_item.done", output_index: 0, item },
    { type: "response.completed", response: { id, usage } },
  ])
    response.write(`event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`);
  response.end();
});
model.listen(0, "127.0.0.1");
await once(model, "listening");

/** Calls the script tool of Codex. */
const exec = (input) => (id) => ({ type: "custom_tool_call", id: `item_${id}`, call_id: id, name: "exec", input });
/** Calls codemode as a tool of a server. */
const codemode = (code) => (id) => ({
  type: "function_call",
  id: `item_${id}`,
  call_id: id,
  namespace: "mcp__axi",
  name: "codemode",
  arguments: JSON.stringify({ code }),
});

/** The names of all tools in the request, also of those in a namespace. */
function toolsOf({ tools = [], input }) {
  const all = [...tools, ...input.flatMap((item) => item.tools ?? [])];
  return all.flatMap((tool) => [tool, ...(tool.tools ?? [])]).map((tool) => tool.name);
}

/** The result of the last call that the model made. */
const lastResult = (from = requests) => JSON.stringify(from.at(-1).input.findLast((item) => item.type.endsWith("_output")).output);

const state = await mkdtemp(join(tmpdir(), "agent-host-"));
const home = join(state, "home");
const folder = join(home, "shop");
await mkdir(folder, { recursive: true });
await mkdir(join(home, ".codex"));
await writeFile(join(home, ".profile"), `export PATH='${process.env.PATH}'\n`);
await writeFile(
  join(home, ".codex/config.toml"),
  `model_provider = "test"
model = "gpt-5.6-luna"
[model_providers.test]
name = "test"
base_url = "http://127.0.0.1:${model.address().port}/v1"
wire_api = "responses"
`,
);
await putCodemode(join(state, "agents"));

/** Opens a chat whose model answers these items. */
async function open(host, ...items) {
  steps = items;
  requests.length = 0;
  const talk = new Talk(host, { id: "codex", options: {} }, folder);
  talk.answerQuestions();
  await talk.open();
  return talk;
}

/** The calls that the chat shows from this line on, each with its last state. */
function callsSince(host, before) {
  const calls = new Map();
  for (const line of host.lines.filter(({ seq }) => seq > before)) {
    const update = updateOf(line);
    if (update?.sessionUpdate?.startsWith("tool_call")) calls.set(update.toolCallId, { ...calls.get(update.toolCallId), ...update });
  }
  return [...calls.values()];
}

const scenarios = {
  "a script has the functions of codemode and the tools of Codex": async (host) => {
    const talk = await open(
      host,
      exec(`const { output } = await bash("echo from the shell; pwd");
      const resources = await tools.list_mcp_resources({});
      return [output, resources, await api("list_mcp_resources")].join(" | ");`),
    );
    const before = host.last;
    await talk.turn(MESSAGE);
    const result = lastResult();
    includes(result, "from the shell");
    includes(result, folder);
    includes(result, "resources");
    const tools = toolsOf(requests[0]);
    equal(tools.includes("exec"), true);
    equal([...REPLACED, "codemode", "list_mcp_resources"].filter((name) => tools.includes(name)).join(), "");
    const check = (calls) => {
      const [script, ...more] = calls.filter((call) => !call._meta?.[PARENT]);
      equal(more.length, 0);
      equal(script.status, "completed");
      const inside = calls.filter((call) => call._meta?.[PARENT] === script.toolCallId);
      equal(inside.length, 2);
      includes(JSON.stringify(inside), "list_mcp_resources");
    };
    check(callsSince(host, before));
    const beforeReplay = host.last;
    await talk.resume();
    check(callsSince(host, beforeReplay));
  },

  "the user stops a script": async (host) => {
    const talk = await open(host, exec('await bash("sleep 15"); return "too late";'), exec('return "next";'));
    const before = host.last;
    await talk.prompt(MESSAGE);
    await talk.update("tool_call_update", before, (update) => update.name === "bash");
    await talk.notify("session/cancel", { sessionId: talk.sessionId });
    await talk.idle(before);
    equal(callsSince(host, before).map((call) => call.status).join(), "failed,cancelled");

    await talk.turn(MESSAGE);
    includes(lastResult(), "next");
  },

  "the model hears a message of the user while a script runs": async (host) => {
    const talk = await open(host, exec('await bash("sleep 8"); return "the end";'), (id) => ({
      type: "function_call",
      id: `item_${id}`,
      call_id: id,
      name: "wait",
      arguments: JSON.stringify({ cell_id: /cell ID ([\w-]+)/.exec(lastResult())?.[1], yield_time_ms: 60_000 }),
    }));
    const before = host.last;
    await talk.prompt(MESSAGE);
    await talk.update("tool_call_update", before, (update) => update.name === "bash");
    await talk.prompt("Hurry up.");
    await talk.idle(before);
    includes(lastResult(), "the end");
  },

  "a helper of Codex has no own tools for files and commands either": async (host) => {
    const start = `const { agent_id } = await tools.multi_agent_v1__spawn_agent({ message: "${TASK_OF_HELPER}" });
      await tools.multi_agent_v1__wait_agent({ targets: [agent_id], timeout_ms: 60_000 });`;
    const talk = await open(host, exec(start));
    await talk.turn(MESSAGE);
    const functions = lastResult(requestsOfHelper);
    includes(functions, "bash");
    // Codex describes its functions in the text of `exec`. It has no switch for view_image there.
    const text = JSON.stringify(requestsOfHelper[0]);
    equal(REPLACED.filter((name) => name !== "view_image" && text.includes(`### \`${name}\``)).join(), "");
    equal(REPLACED.filter((name) => functions.includes(`"${name}\\"`)).join(), "");
  },

  "without the engine, Codex works as before": async (host) => {
    await host.stopAgent("codex");
    const program = join(state, "agents/programs/bin/codemode");
    const broken = '\n[ "$1" = check-codex ] && echo "broken on purpose" >&2 && exit 1\n';
    await writeFile(program, (await readFile(program, "utf8")).replace("\n", broken));
    const before = host.last;
    const talk = await open(host);
    equal(host.lines.some(({ seq, text }) => seq > before && text?.includes("broken on purpose")), true);
    // The first request can leave before the server is there.
    const hasServer = () => requests.length > 0 && toolsOf(requests.at(-1)).includes("codemode");
    for (let turn = 0; turn < 5 && !hasServer(); turn++) {
      if (turn > 0) await pause(2);
      await talk.turn(MESSAGE);
    }
    steps = [codemode('return "it works";')];
    await talk.turn(MESSAGE);
    includes(lastResult(), "it works");
    const tools = toolsOf(requests.at(-1));
    equal(tools.includes("codemode"), true);
    equal(REPLACED.filter((name) => tools.includes(name)).join(), "");
  },
};

const only = process.argv[2];
const host = new Host();
let failed = 0;
try {
  await host.start(state, { HOME: home, HC_NO_PROGRAMS: "1" });
  await host.changeSettings({ codemode_agents: ["codex"] });
  for (const [name, run] of Object.entries(scenarios)) {
    if (only && !name.includes(only)) continue;
    try {
      await run(host);
      console.log(`ok ${name}`);
    } catch (error) {
      failed += 1;
      console.log(`FAILED ${name}: ${error.message}`);
      if (process.env.LINES) await writeFile(process.env.LINES, host.lines.map((line) => JSON.stringify(line)).join("\n"));
    }
  }
} finally {
  await host.stopAgent("codex");
  await host.close();
  model.closeAllConnections();
  model.close();
  await rm(state, { recursive: true, force: true });
}
process.exit(failed && 1);
