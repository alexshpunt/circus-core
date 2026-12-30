// Speaks ACP v1 like OpenCode. The text of a prompt chooses what happens:
//   "finish"  one call and an answer
//   "ask"     a call that waits for a permission
//   "exit"    the process ends in the middle of the work, after the file `go-on` appears
//   "away"    one part of the answer, the next one after the file `go-on` appears, then a permission
// The file `settings` has the variable OPENCODE_CONFIG_CONTENT of the process that opened the last session.
// A steering message "late" comes when the work is already over.
import { existsSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";

const LOOK_AGAIN_MS = 10;
const SESSION = "ses_1";
const PERMISSION = "permission-1";
let folder;
let prompt;
/** The answer to the prompt "away" until now. */
let written = "";

const send = (message) => console.log(JSON.stringify({ jsonrpc: "2.0", ...message }));
const update = (update) => send({ method: "session/update", params: { sessionId: SESSION, update } });
const say = (role, messageId, text) =>
  update({ sessionUpdate: `${role}_message_chunk`, messageId, content: { type: "text", text } });

const call = { toolCallId: "t1", name: "write", title: "write", kind: "edit", locations: [{ path: "/work/a.txt" }] };
const startCall = () => update({ sessionUpdate: "tool_call", ...call, status: "pending", rawInput: {} });
const endCall = () =>
  update({
    sessionUpdate: "tool_call_update",
    toolCallId: "t1",
    status: "completed",
    content: [{ type: "diff", path: "/work/a.txt", oldText: "one\n", newText: "two\n" }],
  });

function write(text) {
  written += text;
  say("agent", "msg_2", text);
}

async function untilGoOn() {
  while (!existsSync(join(folder, "go-on"))) await sleep(LOOK_AGAIN_MS);
}

async function workAway() {
  write("One ");
  await untilGoOn();
  write("two ");
  askPermission();
  writeFileSync(join(folder, "went-on"), "");
}

function finish() {
  endCall();
  say("agent", "msg_2", "Done");
  const usage = { inputTokens: 10, outputTokens: 5, totalTokens: 20, thoughtTokens: 2, cachedReadTokens: 3 };
  end({ stopReason: "end_turn", usage });
}

function end(result) {
  const id = prompt;
  prompt = undefined;
  send({ id, result });
}

const options = [
  {
    id: "model",
    name: "Model",
    type: "select",
    currentValue: "a",
    options: [
      { value: "a", name: "A" },
      { value: "b", name: "B" },
    ],
  },
];

const requests = {
  initialize: () => ({
    protocolVersion: 1,
    agentInfo: { name: "Fake", version: "1" },
    agentCapabilities: { loadSession: true, sessionCapabilities: { fork: {}, list: {}, resume: {}, close: {} } },
    authMethods: [],
    _meta: { steering: { supported: true } },
  }),
  "session/new": ({ cwd, systemPrompt = null }) => {
    folder = cwd;
    writeFileSync(join(folder, "instructions"), JSON.stringify(systemPrompt));
    writeFileSync(join(folder, "settings"), process.env.OPENCODE_CONFIG_CONTENT ?? "null");
    return { sessionId: SESSION, configOptions: options };
  },
  "session/close": () => ({}),
  "session/load": () => {
    // The agent did not read the request yet when it wrote this.
    if (prompt !== undefined) write("more ");
    say("user", "msg_1", "finish");
    startCall();
    if (prompt !== undefined) {
      say("agent", "msg_2", written);
      return { configOptions: options };
    }
    endCall();
    say("agent", "msg_2", "Done");
    return { configOptions: options };
  },
  "session/set_config_option": ({ value }) => {
    options[0].currentValue = value;
    update({ sessionUpdate: "config_option_update", configOptions: options });
    return { configOptions: options };
  },
  "session/prompt": ({ prompt: [{ text }] }, id) => {
    if (prompt !== undefined) throw new Error("One prompt at a time");
    prompt = id;
    startCall();
    if (text === "finish") finish();
    if (text === "ask") askPermission();
    if (text === "away") workAway();
    if (text === "exit") untilGoOn().then(() => process.exit(3));
  },
  "_session/steering": ({ prompt: [{ text }] }) => {
    if (text !== "late") return { outcome: "injected" };
    finish();
    return { outcome: "promptRequired" };
  },
};

function askPermission() {
  const choices = [
    { optionId: "once", kind: "allow_once", name: "Allow once" },
    { optionId: "reject", kind: "reject_once", name: "Reject" },
  ];
  const toolCall = { ...call, status: "pending", rawInput: {} };
  send({
    id: PERMISSION,
    method: "session/request_permission",
    params: { sessionId: SESSION, toolCall, options: choices },
  });
}

for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params, result } = JSON.parse(line);
  if (id === PERMISSION) {
    if (result.outcome.optionId === "once") finish();
  } else if (method === "session/cancel" && prompt !== undefined) {
    send({ method: "$/cancel_request", params: { requestId: PERMISSION } });
    end({ stopReason: "cancelled" });
  } else if (requests[method]) {
    const answer = requests[method](params, id);
    if (answer) send({ id, result: answer });
  }
}
