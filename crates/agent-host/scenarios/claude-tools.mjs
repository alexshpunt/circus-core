// The web tools of Claude Code in the scripts of codemode, and what codemode gives in place of its Monitor. A local server takes the place of the model, so a run costs nothing:
// CODEMODE=<path of the program> node crates/agent-host/scenarios/claude-tools.mjs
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
const CODEMODE = "mcp__axi__codemode";
/** Tools of Claude Code that codemode replaces. */
const REPLACED = ["Read", "Write", "Edit", "NotebookEdit", "Bash", "Glob", "Grep"];
const WEB = ["WebFetch", "WebSearch"];

const namesOf = ({ tools = [] }) => tools.map(({ name }) => name);
/** Claude Code gives most tools only as a list of names in a message, and the model asks for them. */
function toolsOf(body) {
  const lists = JSON.stringify(body.messages).matchAll(/calling them:((?:\\+n\w+)+)/gu);
  return [...namesOf(body), ...[...lists].flatMap(([, names]) => names.split(/\\+n/u).filter(Boolean))];
}
const resultOf = ({ messages }) => [messages.at(-1).content].flat().find(({ type }) => type === "tool_result");

/** Each request of the chat to the model. */
const requests = [];
/** The model runs it once in each chat. */
let script = "";
const model = http.createServer(async (request, response) => {
  if (request.method !== "POST" || !request.url.startsWith("/v1/messages")) return void response.writeHead(404).end("{}");
  const body = await json(request);
  if (request.url.includes("count_tokens")) return void response.end('{"input_tokens":1}');
  const answer = (...content) => reply(response, body, content);
  // WebSearch asks the model to search.
  if (body.tools?.some(({ type }) => type?.startsWith("web_search")))
    return answer(
      { type: "server_tool_use", id: "srvtoolu_1", name: "web_search", input: { query: "circus" } },
      {
        type: "web_search_tool_result",
        tool_use_id: "srvtoolu_1",
        content: [{ type: "web_search_result", title: "A page about the circus", url: "https://example.com/", encrypted_content: "x" }],
      },
    );
  // Claude Code also asks for a title, without these tools.
  if (!namesOf(body).includes("Agent")) return answer({ type: "text", text: "done" });
  requests.push(body);
  if (script === "" || resultOf(body) || !namesOf(body).includes(CODEMODE)) return answer({ type: "text", text: "done" });
  answer({ type: "tool_use", id: "toolu_" + requests.length, name: CODEMODE, input: { code: script } });
});
model.listen(0, "127.0.0.1");
await once(model, "listening");

/** Sends the blocks as the stream of one message. */
function reply(response, { model: name, stream }, content) {
  const usage = { input_tokens: 1, output_tokens: 1 };
  const stop_reason = content.at(-1).type === "tool_use" ? "tool_use" : "end_turn";
  const message = { id: "msg_1", type: "message", role: "assistant", model: name, content, stop_reason, stop_sequence: null, usage };
  if (!stream) return void response.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(message));
  const blocks = content.flatMap((block, index) => {
    const deltas = {
      text: () => [{ type: "text_delta", text: block.text }],
      web_search_tool_result: () => [],
    }[block.type] ?? (() => [{ type: "input_json_delta", partial_json: JSON.stringify(block.input) }]);
    const empty = block.text ? { ...block, text: "" } : block.input ? { ...block, input: {} } : block;
    return [
      { type: "content_block_start", index, content_block: empty },
      ...deltas().map((delta) => ({ type: "content_block_delta", index, delta })),
      { type: "content_block_stop", index },
    ];
  });
  response.writeHead(200, { "content-type": "text/event-stream" });
  for (const event of [
    { type: "message_start", message: { ...message, content: [], stop_reason: null } },
    ...blocks,
    { type: "message_delta", delta: { stop_reason, stop_sequence: null }, usage },
    { type: "message_stop" },
  ])
    response.write("event: " + event.type + "\ndata: " + JSON.stringify(event) + "\n\n");
  response.end();
}

const state = await mkdtemp(join(tmpdir(), "agent-host-"));
const home = join(state, "home");
const folder = join(home, "shop");
await mkdir(folder, { recursive: true });
await writeFile(join(home, ".profile"), "export PATH='" + process.env.PATH + "'\n");
await putCodemode(join(state, "agents"));

/** Runs the script in a new chat, then `next`. Gives the tools of the model, the result, and the calls that the chat shows. */
async function runScript(host, code, next = async () => {}) {
  script = code;
  requests.length = 0;
  const talk = new Talk(host, { id: "claude", options: {} }, folder);
  talk.answerQuestions();
  await talk.open();
  const before = host.last;
  // The first request can leave before codemode is there.
  const isDone = () => requests.length > 0 && resultOf(requests.at(-1)) !== undefined;
  for (let turn = 0; turn < 5 && !isDone(); turn++) {
    if (turn > 0) await pause(2);
    await talk.turn("Run the script.");
  }
  equal(isDone(), true);
  const [last] = requests.slice(-1);
  script = "";
  await next();
  const updates = host.lines.filter(({ seq }) => seq > before).map(updateOf);
  await host.stopAgent("claude");
  return {
    tools: toolsOf(last),
    result: JSON.stringify(resultOf(last).content),
    calls: JSON.stringify(updates.filter((update) => update?._meta?.[PARENT])),
  };
}

const scenarios = {
  "a script searches the web with Claude Code": async (host) => {
    const { tools, result, calls } = await runScript(
      host,
      `const found = await tools.claude.WebSearch({ query: "circus", mode: "standard" });
      const shell = await tools.claude.Bash({ command: "echo wrong" }).catch(() => "no shell");
      return [found, shell, await api("claude")].join(" | ");`,
    );
    includes(result, "A page about the circus");
    includes(result, "no shell");
    includes(result, "WebFetch(args");
    includes(calls, "WebSearch");
    equal([...REPLACED, ...WEB].filter((name) => tools.includes(name)).join(), "");
    equal(["Agent", "TaskStop", "CronCreate"].filter((name) => !tools.includes(name)).join(), "");
  },

  "a line of a running command wakes Claude Code": async (host) => {
    const command = "sleep 5; echo READY; sleep 60";
    const { result } = await runScript(
      host,
      `const { session } = await bash("${command}", { background: true });
      return tmux("wake-on-text -t " + session + " READY");`,
      async () => {
        const wakes = () => JSON.stringify(requests.at(-1).messages.at(-1)).includes("printed a line");
        for (let second = 0; second < 20 && !wakes(); second++) await pause(1);
        equal(wakes(), true);
      },
    );
    includes(result, "gives you a message");
  },

  "without the second process, the model keeps the web tools": async (host) => {
    const program = join(state, "agents/programs/bin/codemode");
    const broken = '\n[ "$1" = check-agent-server ] && echo "broken on purpose" >&2 && exit 1\n';
    await writeFile(program, (await readFile(program, "utf8")).replace("\n", broken));
    const before = host.last;
    const { tools, result } = await runScript(host, 'return (await bash("echo from the shell")).output;');
    includes(result, "from the shell");
    equal(host.lines.some(({ seq, text }) => seq > before && text?.includes("broken on purpose")), true);
    equal(WEB.filter((name) => !tools.includes(name)).join(), "");
    equal(REPLACED.filter((name) => tools.includes(name)).join(), "");
  },
};

const host = new Host();
let failed = 0;
try {
  const address = "http://127.0.0.1:" + model.address().port;
  await host.start(state, { HOME: home, HC_NO_PROGRAMS: "1", ANTHROPIC_BASE_URL: address, ANTHROPIC_AUTH_TOKEN: "none" });
  await host.changeSettings({ codemode_agents: ["claude"] });
  for (const [name, run] of Object.entries(scenarios)) {
    try {
      await run(host);
      console.log("ok " + name);
    } catch (error) {
      failed += 1;
      console.log("FAILED " + name + ": " + error.message);
    }
  }
} finally {
  await host.close();
  model.closeAllConnections();
  model.close();
  // Claude Code still writes its log while it ends.
  await rm(state, { recursive: true, force: true, maxRetries: 10 });
}
process.exit(failed && 1);
