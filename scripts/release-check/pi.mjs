// Speaks the RPC mode of Pi without a model. A prompt that starts with "run: " is a shell command, and the answer is its
// output. Each other prompt gets the answer "Read: " with the prompt.
import { exec } from "node:child_process";
import { createInterface } from "node:readline";

const COMMAND = "run: ";
const model = { provider: "fake", id: "small", name: "Small" };
const entries = [];
let turns = Promise.resolve();

const print = (record) => process.stdout.write(`${JSON.stringify(record)}\n`);

function sessionId() {
  const flag = Math.max(process.argv.indexOf("--session-id"), process.argv.indexOf("--session"));
  return process.argv[flag + 1];
}

const answers = {
  get_state: () => ({ sessionId: sessionId(), model, thinkingLevel: "off", steeringMode: "all", followUpMode: "all", autoCompactionEnabled: true }),
  get_available_models: () => ({ models: [model] }),
  get_available_thinking_levels: () => ({ levels: ["off"] }),
  get_commands: () => ({ commands: [] }),
  get_session_stats: () => ({ tokens: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 }, cost: 0, contextUsage: { tokens: 0, contextWindow: 100 } }),
  get_entries: ({ since }) => ({ entries: entriesAfter(since), leafId: entries.at(-1)?.id ?? null }),
};

const entriesAfter = (id) => entries.slice(entries.findIndex((entry) => entry.id === id) + 1);

function begin(message) {
  print({ type: "message_start", message });
  const parentId = entries.at(-1)?.id ?? null;
  entries.push({ type: "message", id: `e${process.pid}-${entries.length}`, parentId, timestamp: new Date().toISOString(), message });
}

function answerTo(prompt) {
  if (!prompt.startsWith(COMMAND)) return `Read: ${prompt}`;
  const { promise, resolve } = Promise.withResolvers();
  // A command that fails answers too, so the check shows why.
  exec(prompt.slice(COMMAND.length), (error, stdout, stderr) => resolve(`${stdout}${stderr}${error ?? ""}`));
  return promise;
}

async function turn(prompt) {
  print({ type: "agent_start" });
  const user = { role: "user", content: [{ type: "text", text: prompt }], timestamp: Date.now() };
  begin(user);
  print({ type: "message_end", message: user });

  const text = await answerTo(prompt);
  const usage = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, reasoning: 0, totalTokens: 0 };
  const content = [{ type: "text", text }];
  const says = { role: "assistant", content, timestamp: Date.now(), provider: "fake", model: "small", usage, stopReason: "stop" };
  begin(says);
  print({ type: "message_update", assistantMessageEvent: { type: "text_delta", contentIndex: 0, delta: text } });
  print({ type: "message_update", assistantMessageEvent: { type: "text_end", contentIndex: 0, content: text } });
  print({ type: "message_end", message: says });
  print({ type: "agent_settled", aborted: false });
}

createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, type, ...rest } = JSON.parse(line);
  const respond = (data) => print({ type: "response", id, command: type, success: true, data });
  if (type !== "prompt") return respond(answers[type]?.(rest));
  respond({ disposition: "started" });
  // The host switches the extensions of Circus with a command that starts no turn.
  if (!rest.message.startsWith("/circus-")) turns = turns.then(() => turn(rest.message));
});
