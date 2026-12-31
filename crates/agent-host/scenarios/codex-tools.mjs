// The scripts of Codex on the engine of codemode. A local server takes the place of the model, so a run costs nothing:
// CODEMODE=<path of the program> node crates/agent-host/scenarios/codex-tools.mjs
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { json } from "node:stream/consumers";
import { equal, includes, until } from "./checks.mjs";
import { putCodemode } from "./codemode.mjs";
import { Host } from "./host.mjs";
import { Talk, updateOf } from "./talk.mjs";

const PARENT = "app.circus/parentToolCallId";
/** Tools of Codex that codemode replaces. */
const REPLACED = ["shell", "shell_command", "exec_command", "write_stdin", "apply_patch", "view_image"];

/** Each request to the model. */
const requests = [];
/** What the model answers, one item for each request. After them it says done. */
let steps = [];
const model = http.createServer(async (request, response) => {
  if (!request.url.endsWith("/responses")) return void response.writeHead(404).end("{}");
  requests.push(await json(request));
  const id = String(requests.length);
  const done = { type: "message", id: `message_${id}`, role: "assistant", content: [{ type: "output_text", text: "done" }] };
  const item = steps.shift()?.(`call_${id}`) ?? done;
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

const resultOf = (request) => JSON.stringify(request.input.at(-1).output);

const state = await mkdtemp(join(tmpdir(), "agent-host-"));
const home = join(state, "home");
const folder = join(home, "shop");
await mkdir(folder, { recursive: true });
await mkdir(join(home, ".codex"));
await writeFile(join(home, ".profile"), `export PATH='${process.env.PATH}'\n`);
await writeFile(
  join(home, ".codex/config.toml"),
  `model_provider = "test"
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
      const time = await tools.clock__curr_time({});
      return [output, Object.keys(time), await api("clock__curr_time")].join(" | ");`),
    );
    const before = host.last;
    await talk.turn("Run the script.");
    const result = resultOf(requests.at(-1));
    includes(result, "from the shell");
    includes(result, folder);
    includes(result, "current_time");
    const tools = toolsOf(requests[0]);
    equal(tools.includes("exec"), true);
    equal([...REPLACED, "codemode", "clock__curr_time"].filter((name) => tools.includes(name)).join(), "");
    const check = (calls) => {
      const [script, ...more] = calls.filter((call) => !call._meta?.[PARENT]);
      equal(more.length, 0);
      equal(script.status, "completed");
      const inside = calls.filter((call) => call._meta?.[PARENT] === script.toolCallId);
      equal(inside.length, 2);
      includes(JSON.stringify(inside), "clock__curr_time");
    };
    check(callsSince(host, before));
    const beforeReplay = host.last;
    await talk.resume();
    check(callsSince(host, beforeReplay));
  },

  "the user stops a script": async (host) => {
    const talk = await open(host, exec('await bash("echo $$ > pid; exec sleep 300"); return "too late";'));
    const before = host.last;
    await talk.prompt("Run the script.");
    const pid = async () => Number(await readFile(join(folder, "pid"), "utf8").catch(() => 0));
    await until("running", pid, 30);
    await talk.notify("session/cancel", { sessionId: talk.sessionId });
    await talk.idle(before);
    const isOver = async () => {
      try {
        process.kill(await pid(), 0);
        return false;
      } catch {
        return true;
      }
    };
    await until("stopped", isOver, 10);
    equal(callsSince(host, before).some((call) => call.status === "completed"), false);
  },

  "without the engine, Codex works as before": async (host) => {
    await host.stopAgent("codex");
    const program = join(state, "agents/programs/bin/codemode");
    await writeFile(program, (await readFile(program, "utf8")).replace("\n", '\n[ "$1" = check-codex ] && exit 1\n'));
    const talk = await open(host, codemode('return "it works";'));
    await talk.turn("Run the script.");
    includes(resultOf(requests.at(-1)), "it works");
    const tools = toolsOf(requests[0]);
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
