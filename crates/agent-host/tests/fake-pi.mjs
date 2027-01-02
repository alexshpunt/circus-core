// Speaks the RPC mode of Pi with fixed answers. One run has thoughts, a tool call, a question and an answer.
// A prompt with "long" gets two more calls, and one with "block" gets an answer with a code block. One with
// "jump <folder>" first moves the session to that folder. After one with "more", an extension and then the user in
// the terminal write a message each, in the same millisecond. One that starts with "just", also from
// an agent, is a turn without work.
// The answer to one with "half" ends in the middle of an emoji, as when a program cuts a text by its UTF-16 units.
// "just past <count> <length>" first stores so many long messages, as if the session were old.
// With the file "keeps-sessions" in its folder, it stores its sessions there, and another process finds them again.
// During one with "late", Pi reads its entries at once, but its answer comes only after the end of the run.
// With the bridge, an extension takes voice messages after a change of the model, and a subscription pays the new model.
// As the bridge, it tells the limits while the host wants them. Each model has a provider of its own there.
// A compaction by itself keeps what follows from the last message on. With "archive", it moves the entries before it from
// the session file to the archive, as pi-compact does. Its statistics count only the entries that it still has.
// After "just slow", the extensions need time at the end of the run, and one of them starts a compaction. As in Pi, a prompt
// that comes before the end of the run is lost then, and one during a compaction is refused.
// It fails to compact with the instructions "fail", and it only queues its task from Circus.
// With the file "works-at-its-end" in its folder, a turn begins just before it ends, and its end stops the turn.
// With the file "crashes-in-fork" in its folder, a Pi that makes a fork ends with an error.
import { appendFileSync, copyFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { createInterface } from "node:readline";
import { setTimeout as wait } from "node:timers/promises";

const print = (record) => process.stdout.write(`${JSON.stringify(record)}\n`);
const flag = (name) => process.argv[process.argv.indexOf(name) + 1];
// Pi opens a session of another folder only after a question in the terminal, but it copies one without a question.
const sessionId = process.argv.includes("--fork") ? copySession(flag("--fork")) : flag("--session-id");

function copySession(source) {
  let copy = `${source}-fork`;
  for (let number = 2; existsSync(`${copy}.entries`); number++) copy = `${source}-fork${number}`;
  if (existsSync(`${source}.entries`)) copyFileSync(`${source}.entries`, `${copy}.entries`);
  return copy;
}

const crash = () => {
  console.error("Error: This extension ctx is stale\n    at tick (timer.ts:7:3)");
  process.exit(3);
};
if (process.argv.includes("--fork") && existsSync("crashes-in-fork")) crash();

// The bridge of Circus registers its commands. The rest of an entry repeats what the bridge got.
const isExtended = process.argv.includes("--extension");
const bridge = ["circus-switch", "circus-send", "circus-fork", "circus-rewind", "circus-context", "circus-limits"].map((name) => ({ name, source: "extension" }));

const model = { provider: "fake", id: "small", name: "Small" };
const large = { provider: "fake", id: "large", name: "Large", contextWindow: 272000, cost: { input: 1.25, output: 10, cacheRead: 0.1, cacheWrite: 0 }, input: ["text", "image"] };
const answers = {
  get_state: { sessionId, model, thinkingLevel: "low", steeringMode: "all", followUpMode: "all", autoCompactionEnabled: true },
  get_available_models: { models: [model, large] },
  get_available_thinking_levels: { levels: ["off", "low"] },
  get_commands: { commands: [{ name: "skill:look", description: "Look closely", source: "skill" }, ...(isExtended ? bridge : [])] },
};

const user = { role: "user", content: [{ type: "text", text: "Go" }], timestamp: 100 };
const call = { type: "toolCall", id: "t1", name: "read", arguments: { path: "a.txt" } };
const usage = { input: 5, output: 3, cacheRead: 2, cacheWrite: 0, reasoning: 1, totalTokens: 10, cost: { total: 0.25 } };
const thinks = { role: "assistant", content: [{ type: "thinking", thinking: "Hm" }, call], timestamp: 200, provider: "fake", model: "small", usage, stopReason: "toolUse" };
const result = { role: "toolResult", toolCallId: "t1", toolName: "read", content: [{ type: "text", text: "A" }], isError: false, timestamp: 300 };
let says = "Done";
const openSession = process.argv.includes("--session") ? flag("--session") : sessionId;
const sessionFile = existsSync("keeps-sessions") && `${openSession}.entries`;
let entries = sessionFile && existsSync(sessionFile) ? JSON.parse(readFileSync(sessionFile, "utf8")) : [];
let stored = entries.length;
let leaf = entries.at(-1)?.id ?? null;
let aborts = 0;
let queued = false;
let moreCalls = [];
let writesMore = false;
let answersLate = false;
let lateAnswers = [];
let settles = false;
let compacts = false;

const stream = (assistantMessageEvent) => print({ type: "message_update", assistantMessageEvent });
const keep = (entry) => {
  entries.push({ id: `e${stored++}`, parentId: leaf, timestamp: new Date().toISOString(), ...entry });
  leaf = entries.at(-1).id;
  if (sessionFile) writeFileSync(sessionFile, JSON.stringify(entries));
};
const linesOf = (entries) => entries.map((entry) => `${JSON.stringify(entry)}\n`).join("");
const archive = () => {
  const session = `${process.cwd()}/${openSession}`;
  appendFileSync(`${session}.archive.jsonl`, linesOf(entries));
  entries = [];
  writeFileSync(`${session}.jsonl`, linesOf([{ type: "session", id: openSession, cwd: process.cwd() }]));
};
const statistics = () => {
  const spent = entries.flatMap(({ message }) => message?.usage ?? []);
  const sum = (count) => spent.reduce((total, usage) => total + count(usage), 0);
  const tokens = { input: sum((usage) => usage.input), output: sum((usage) => usage.output), cacheRead: sum((usage) => usage.cacheRead), cacheWrite: 0, total: sum((usage) => usage.totalTokens) };
  return { sessionFile: `${process.cwd()}/${openSession}.jsonl`, tokens, cost: sum((usage) => usage.cost.total), contextUsage: { tokens: 10, contextWindow: existsSync("large-context") ? 200_000 : 100 } };
};
const show = (message) => {
  print({ type: "message_start", message });
  keep({ type: "message", message });
};
const compact = (archives) => {
  print({ type: "compaction_start", reason: "threshold" });
  const facts = { summary: "Went", firstKeptEntryId: leaf, tokensBefore: 1200 };
  // An extension can move what came before out of the session.
  if (archives) archive();
  keep({ type: "compaction", ...facts });
  print({ type: "compaction_end", reason: "threshold", result: facts, aborted: false, willRetry: false });
};

async function compactSlowly(fails) {
  compacts = true;
  print({ type: "compaction_start", reason: "manual" });
  await wait(100);
  compacts = false;
  const end = fails ? { errorMessage: "No model" } : { result: { summary: "Went" } };
  print({ type: "compaction_end", reason: "manual", ...end, aborted: false, willRetry: false });
}

async function settleSlowly() {
  settles = true;
  print({ type: "agent_end", messages: [] });
  await wait(100);
  const compaction = compactSlowly();
  settles = false;
  print({ type: "agent_settled", aborted: false });
  await compaction;
}

// The session gets a new file, and only its first line tells the new folder.
function jumpTo(folder) {
  const sessionFile = `${folder}/${sessionId}.jsonl`;
  writeFileSync(sessionFile, `${JSON.stringify({ type: "session", id: sessionId, cwd: folder })}\n{"type":"message"}\n`);
  answers.get_state = { ...answers.get_state, sessionFile };
}

function startRun(compacts, archives) {
  print({ type: "agent_start" });
  if (queued) print({ type: "queue_update", steering: [], followUp: [] });
  queued = false;
  show(user);
  print({ type: "message_end", message: user });
  if (compacts) compact(archives);
  show(thinks);
  stream({ type: "thinking_delta", contentIndex: 0, delta: "Hm" });
  stream({ type: "thinking_end", contentIndex: 0, content: "Hm" });
  stream({ type: "toolcall_start", contentIndex: 1, id: "t1", toolName: "read" });
  stream({ type: "toolcall_delta", contentIndex: 1, delta: '{"path":' });
  stream({ type: "toolcall_delta", contentIndex: 1, delta: '"a.txt"}' });
  stream({ type: "toolcall_end", contentIndex: 1, toolCall: call });
  print({ type: "message_end", message: thinks });
  print({ type: "tool_execution_start", toolCallId: "t1", toolName: "read", args: call.arguments });
  print({ type: "extension_ui_request", id: "q1", method: "confirm", title: "Read it?", message: "a.txt" });
}

// Writes a short part each few milliseconds. Each one starts with its number.
function flood(parts) {
  print({ type: "agent_start" });
  show({ ...user, content: "flood", timestamp: 1000 });
  const message = { ...thinks, content: [{ type: "text", text: "" }], timestamp: 1001, stopReason: "stop" };
  show(message);
  let part = 0;
  const timer = setInterval(() => {
    stream({ type: "text_delta", contentIndex: 0, delta: `${part++} ${"x".repeat(500)}\n` });
    if (part < parts) return;
    clearInterval(timer);
    print({ type: "message_end", message });
    print({ type: "agent_settled", aborted: false });
  }, 10);
}

function endRun() {
  print({ type: "tool_execution_end", toolCallId: "t1", toolName: "read", result, isError: false, durationMs: 4 });
  show(result);
  for (const toolCallId of moreCalls) {
    show({ ...thinks, content: [{ ...call, id: toolCallId }] });
    print({ type: "tool_execution_start", toolCallId, toolName: "read", args: call.arguments });
    print({ type: "tool_execution_end", toolCallId, toolName: "read", result, isError: false, durationMs: 4 });
    show({ ...result, toolCallId });
  }
  const message = { ...thinks, content: [{ type: "text", text: says }], timestamp: 400, stopReason: "stop" };
  show(message);
  stream({ type: "text_delta", contentIndex: 0, delta: says });
  stream({ type: "text_end", contentIndex: 0, content: says });
  print({ type: "message_end", message });
  if (writesMore) {
    keep({ type: "custom", customType: "circus:extension-message", data: { timestamp: 500 } });
    print({ type: "entry_appended", entry: entries.at(-1) });
    show({ role: "user", content: "Approved", timestamp: 500 });
    show({ role: "user", content: "Fine", timestamp: 500 });
  }
  print({ type: "made_up_event" });
  print({ type: "agent_settled", aborted: false });
  answersLate = false;
  for (const answer of lateAnswers.splice(0)) answer();
}

let wantsLimits = false;
function tellLimits() {
  const provider = answers.get_state.model.id;
  const meters = [{ meterId: "session", label: "5 hours", window: "PT5H", usedPercent: 34, status: "ok" }];
  if (wantsLimits) print({ type: "extension_ui_request", id: "l1", method: "setStatus", statusKey: "circus:limits", statusText: JSON.stringify({ provider, name: provider, pools: [{ poolId: "plan", label: "Plan", meters }] }) });
}

// Says only this, without a question.
function answer(request, text) {
  print({ type: "agent_start" });
  const asked = { ...user, content: request, timestamp: 2000 + entries.length };
  show(asked);
  print({ type: "message_end", message: asked });
  const content = [{ type: "text", text }];
  const message = { ...thinks, content, timestamp: 2000 + entries.length, stopReason: "stop" };
  show(message);
  stream({ type: "text_delta", contentIndex: 0, delta: text });
  stream({ type: "text_end", contentIndex: 0, content: text });
  print({ type: "message_end", message });
  print({ type: "agent_settled", aborted: false });
}

const commands = createInterface({ input: process.stdin });
let ends = false;
const end = () => {
  if (ends || !existsSync("works-at-its-end")) return;
  ends = true;
  print({ type: "agent_start" });
  print({ type: "agent_settled", aborted: true });
};
commands.on("close", end);
// The core tells the keeper and Pi at once.
for (const signal of ["SIGTERM", "SIGHUP"]) {
  process.on(signal, () => {
    end();
    process.stdout.write("", () => process.exit(1));
  });
}
commands.on("line", (line) => {
  const { id, type, ...rest } = JSON.parse(line);
  const respond = (data) => print({ type: "response", id, command: type, success: true, data });

  if (type === "extension_ui_response") return rest.confirmed ? endRun() : process.exit(3);
  if (type === "get_entries") {
    const known = entries.findIndex((entry) => entry.id === rest.since);
    const data = { entries: entries.slice(known + 1), leafId: leaf };
    return answersLate ? lateAnswers.push(() => respond(data)) : respond(data);
  }
  if (type === "get_session_stats") return respond(statistics());
  if (type === "set_model") {
    answers.get_state = { ...answers.get_state, model: large, thinkingLevel: "off" };
    print({ type: "thinking_level_changed", level: "off" });
    if (isExtended) print({ type: "extension_ui_request", id: "v1", method: "setStatus", statusKey: "circus:voice", statusText: '{"message":true}' });
    if (isExtended) print({ type: "extension_ui_request", id: "s1", method: "setStatus", statusKey: "circus:subscription", statusText: "true" });
    tellLimits();
    return respond(large);
  }
  if (type === "prompt" && settles) return;
  // It offers this option and does not take it.
  if (type === "set_follow_up_mode") return print({ type: "response", id, command: type, success: false, error: "Not now" });
  if (type === "prompt" && compacts) return print({ type: "response", id, command: type, success: false, error: "Pi compacts" });
  if (type === "compact") return compactSlowly(rest.customInstructions === "fail").then(() => respond({ summary: "Went" }));
  if (type === "prompt" && rest.message.startsWith('<circus from="Task">')) return respond({ disposition: "queued" });
  if (type === "prompt" && rest.message === "without login") {
    const error = "No API key found for the selected model.\n\nUse /login to log into a provider via OAuth or API key.";
    return print({ type: "response", id, command: type, success: false, error });
  }
  if (type === "prompt" && rest.message.includes("queue")) {
    // The end of a background command wakes Pi. It works already, but tells it later.
    queued = true;
    print({ type: "queue_update", steering: [rest.message], followUp: [] });
    respond({ disposition: "queued" });
    return setTimeout(startRun, 100, false);
  }
  if (type === "prompt" && rest.message.startsWith("/circus-fork ")) {
    if (rest.message.includes("crash")) crash();
    // The answer of Pi does not tell whether its extension failed.
    if (!rest.message.includes("gone")) answers.get_state = { ...answers.get_state, sessionId: `${flag("--session")}-fork` };
    return respond({ disposition: "handled" });
  }
  if (type === "prompt" && rest.message.startsWith("/circus-rewind ")) {
    const { entry } = JSON.parse(rest.message.slice("/circus-rewind ".length));
    leaf = entries.find(({ id }) => id === entry).parentId;
    return respond({ disposition: "handled" });
  }
  if (type === "prompt" && rest.message.startsWith("/circus-context ")) {
    const { path } = JSON.parse(rest.message.slice("/circus-context ".length));
    // A test changes the system prompt with this file, and breaks the report with an empty one.
    const rules = existsSync("rules.txt") ? readFileSync("rules.txt", "utf8") : "Be kind";
    if (!rules) {
      writeFileSync(path, "broken");
      return respond({ disposition: "handled" });
    }
    const prompt = { kind: "prompt", items: [{ name: "rules", tokens: 2, text: rules }] };
    writeFileSync(path, JSON.stringify({ used: 10, size: 100, parts: [prompt, { kind: "talk", items: [{ name: "user", role: "user", tokens: 10, text: "Go" }] }] }));
    return respond({ disposition: "handled" });
  }
  if (type === "prompt" && rest.message.startsWith("/circus-limits ")) {
    wantsLimits = JSON.parse(rest.message.slice("/circus-limits ".length)).on ?? wantsLimits;
    tellLimits();
    return respond({ disposition: "handled" });
  }
  if (type === "prompt" && rest.message.startsWith("/circus-")) {
    respond({ disposition: "handled" });
    for (const customType of ["test:got", "test:other"]) {
      keep({ type: "custom", customType, data: rest.message });
      print({ type: "entry_appended", entry: entries.at(-1) });
    }
    return;
  }
  if (type === "prompt" && rest.message.startsWith("flood ")) {
    respond({ disposition: "started" });
    return flood(Number(rest.message.slice(6)));
  }
  if (type === "prompt" && rest.message.startsWith("noise ")) {
    respond({ disposition: "started" });
    for (let line = Number(rest.message.slice(6)); line > 0; line--) process.stdout.write(`${"x".repeat(140_000)}\n`);
    return;
  }
  const [, words] = /say<<(.*?)>>/s.exec(rest.message ?? "") ?? [];
  if (type === "prompt" && words) {
    respond({ disposition: "started" });
    return answer(rest.message, words);
  }
  if (type === "prompt" && /^(<circus[^>]*>)?just/.test(rest.message)) {
    respond({ disposition: "started" });
    print({ type: "agent_start" });
    const [, count = 0, length] = /^just past (\d+) (\d+)$/.exec(rest.message) ?? [];
    for (let number = 0; number < count; number++) {
      const text = `${number} "${"x".repeat(length)}"`;
      keep({ type: "message", message: { ...user, content: [{ type: "text", text }], timestamp: 1000 + number } });
    }
    show({ ...user, content: rest.message, timestamp: 600 + entries.length });
    if (rest.message === "just slow") return settleSlowly();
    return print({ type: "agent_settled", aborted: false });
  }
  if (type === "prompt") {
    respond({ disposition: "started" });
    moreCalls = rest.message.includes("long") ? ["t2", "t3"] : [];
    const [, folder] = /^jump (.+)$/.exec(rest.message) ?? [];
    if (folder) jumpTo(folder);
    writesMore = rest.message.includes("more");
    answersLate = rest.message.includes("late");
    says = rest.message.includes("block") ? "Look:\n\n```notes\nA\n```" : "Done";
    if (rest.message.includes("half")) says = "Flag 🇮".slice(0, -1);
    return startRun(rest.message.includes("compact"), rest.message.includes("archive"));
  }
  if (type === "set_session_name") print({ type: "session_info_changed", name: rest.name });
  if (type === "abort") {
    aborts += 1;
    print({ type: "agent_settled", aborted: true });
    // The end of a background command wakes Pi once.
    if (aborts === 1) print({ type: "agent_start" });
  }
  respond(answers[type]);
});
