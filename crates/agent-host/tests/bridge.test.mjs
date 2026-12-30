// The half of Circus in Pi hands the instructions of its extensions to the agent. tests/extensions.rs runs this.
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import bridge, { useShellThatIsThere } from "../src/extensions/bridge.js";

/** Plays a Pi that loads its extensions again with each call of load. */
function createPi() {
  let commands, listeners, events;
  const entries = [], statuses = [];
  // The model of the session and its sign-in.
  const model = { provider: "fake" }, signIn = {};
  const modelRegistry = {
    isUsingOAuth: () => !!signIn.oauth,
    getProvider: () => ({ auth: { oauth: { isSubscription: signIn.isSubscription } } }),
  };
  const ctx = { model, modelRegistry };
  const ui = { setStatus: (key, text) => statuses.push([key, text]) };
  const load = () => {
    commands = new Map();
    listeners = new Map();
    events = new Map();
    bridge({
      registerCommand: (name, { handler }) => commands.set(name, handler),
      on: (name, listener) => listeners.set(name, listener),
      events: { emit() {}, on: (name, listener) => events.set(name, listener) },
      appendEntry: (type, data) => entries.push({ type, data }),
    });
  };
  load();
  return {
    load,
    entries,
    signIn,
    told: (name) => statuses.filter(([key]) => key === name).map(([, text]) => text),
    forget: () => statuses.splice(0),
    changeModel: () => listeners.get("model_select")({ model }, ctx),
    declareVoice: (voice) => events.get("circus:voice")(voice),
    start: (mode) => listeners.get("session_start")({}, { ...ctx, mode, ui }),
    write: (source, text) => listeners.get("input")({ source, text }),
    startMessage: (role, text, timestamp) =>
      listeners.get("message_start")({ message: { role, content: [{ type: "text", text }], timestamp } }),
    fork: (entry, ctx) => commands.get("circus-fork")(JSON.stringify({ entry }), ctx),
    rewind: (entry, ctx) => commands.get("circus-rewind")(JSON.stringify({ entry }), ctx),
    async tellContext(messages, usage) {
      const folder = mkdtempSync(join(tmpdir(), "circus-context-")), path = join(folder, "report.json");
      const ctx = { sessionManager: { buildSessionProjection: () => ({ messages }) }, getContextUsage: () => usage };
      try {
        await commands.get("circus-context")(JSON.stringify({ path }), ctx);
        return JSON.parse(readFileSync(path, "utf8"));
      } finally {
        rmSync(folder, { recursive: true });
      }
    },
    turn: (name, on, instructions) => commands.get("circus-switch")(JSON.stringify({ name, on, instructions }), ctx),
    toModel: (messages) => listeners.get("context")({ messages })?.messages ?? messages,
    sectionsAfter(sections) {
      const systemPromptOptions = { sections: { ...sections } };
      listeners.get("before_agent_start")({ systemPromptOptions }, ctx);
      return systemPromptOptions.sections;
    },
  };
}

test("the agent has the instructions of the extensions that are on, also after a reload", async () => {
  const pi = createPi();
  await pi.turn("board", true, "Move the cards.");
  await pi.turn("notes", true, "");
  assert.deepEqual(pi.sectionsAfter({ own: "stays" }), { own: "stays", circus_board: "Move the cards." });
  pi.load();
  assert.deepEqual(pi.sectionsAfter(), { circus_board: "Move the cards." });
  await pi.turn("board", false, "Move the cards.");
  assert.deepEqual(pi.sectionsAfter({ circus_board: "Move the cards." }), {});
});

test("a fork from an answer keeps the answer", async () => {
  const forks = [];
  await createPi().fork("e7", { fork: async (...fork) => forks.push(fork) });
  assert.deepEqual(forks, [["e7", { position: "at" }]]);
});

test("Pi goes back only after its work ended", async () => {
  const calls = [];
  await createPi().rewind("e7", {
    waitForIdle: async () => calls.push("idle"),
    navigateTree: async (...place) => calls.push(place),
  });
  assert.deepEqual(calls, ["idle", ["e7", { summarize: false }]]);
});

test("the session says which messages an extension wrote", () => {
  const pi = createPi();
  pi.write("interactive", "Wait");
  pi.write("extension", "Approved");
  pi.write("rpc", "Go on");
  pi.startMessage("user", "Wait", 1);
  pi.startMessage("assistant", "Approved", 2);
  pi.startMessage("user", "Go on", 3);
  pi.startMessage("user", "Approved", 4);
  pi.startMessage("user", "Approved", 5);
  assert.deepEqual(pi.entries, [{ type: "circus:extension-message", data: { timestamp: 4 } }]);
});

test("a lost message of an extension does not claim the same words of the user", () => {
  const pi = createPi();
  pi.write("extension", "Approved");
  pi.write("rpc", "Approved");
  pi.startMessage("user", "Approved", 1);
  assert.deepEqual(pi.entries, []);
});

test("the host learns whether an extension takes voice messages, also before and after the start of the session", () => {
  const yes = '{"message":true}', no = undefined;
  const pi = createPi();
  pi.declareVoice({ message: true });
  assert.deepEqual(pi.told("circus:voice"), [], "nobody listens yet");
  pi.start("rpc");
  pi.declareVoice({ message: false });
  pi.load();
  pi.start("rpc");
  assert.deepEqual(pi.told("circus:voice"), [yes, no, no]);
});

test("a new host learns again that an extension takes voice messages", async () => {
  const pi = createPi();
  pi.start("rpc");
  pi.declareVoice({ message: true });
  pi.forget();
  await pi.turn("board", true, "");
  assert.deepEqual(pi.told("circus:voice"), ['{"message":true}']);
});

test("the host learns whether a subscription pays the model, also after a change of the model or of the sign-in", async () => {
  const pi = createPi(), next = () => {
    const told = pi.told("circus:subscription");
    pi.forget();
    return told;
  };
  pi.start("rpc");
  assert.deepEqual(next(), [undefined], "an API key");
  Object.assign(pi.signIn, { oauth: true, isSubscription: false });
  pi.changeModel();
  assert.deepEqual(next(), [undefined], "a sign-in that is no subscription");
  pi.signIn.isSubscription = true;
  pi.changeModel();
  assert.deepEqual(next(), ["true"]);
  pi.sectionsAfter();
  assert.deepEqual(next(), [], "nothing changed");
  await pi.turn("board", true, "");
  assert.deepEqual(next(), ["true"], "a new host");
  pi.signIn.oauth = false;
  pi.sectionsAfter();
  assert.deepEqual(next(), [undefined], "the user signed out");
});

test("a terminal shows no status line", () => {
  const pi = createPi();
  pi.start("tui");
  pi.declareVoice({ message: true });
  assert.deepEqual([...pi.told("circus:voice"), ...pi.told("circus:subscription")], []);
});

test("a model that does not hear gets the words of a recording, and one that hears gets the recording again", () => {
  const folder = mkdtempSync(join(tmpdir(), "circus-voice-"));
  try {
    writeFileSync(join(folder, "a.txt"), "Fix the $& bug");
    const [known, unknown] = ["a", "b"].map((name) => `<voice-message path="${join(folder, name)}.wav"/>`);
    const messages = [
      { role: "user", content: `Listen:\n${known}` },
      { role: "user", content: [{ type: "text", text: unknown }, { type: "image", data: "" }] },
      { role: "assistant", content: [{ type: "text", text: known }] },
    ];
    const pi = createPi();
    pi.start("rpc");
    const heard = pi.toModel(messages);
    assert.equal(heard[0].content, "Listen:\nFix the $& bug");
    assert.deepEqual(heard.slice(1), messages.slice(1));
    pi.declareVoice({ message: true });
    assert.deepEqual(pi.toModel(messages), messages);
  } finally {
    rmSync(folder, { recursive: true });
  }
});

const text = (words) => [{ type: "text", text: words }];
const FULL_CONTEXT = [
  {
    role: "system",
    content: "",
    sections: {
      preamble: "You help.",
      rules: "<rules>\nOld\n</rules>",
      project_context: '<project_context>\n\n<project_instructions path="/shop/AGENTS.md">\nUse tabs.\n</project_instructions>\n\n</project_context>',
      skills: "<skills>\n  <skill>\n    <name>fix</name>\n    <description>Use for &quot;bugs&quot;</description>\n  </skill>\n</skills>",
    },
    toolsAdded: [{ name: "read", description: "Read a file", parameters: { type: "object" } }, { name: "gone", description: "" }],
  },
  { role: "user", content: text("Look") },
  { role: "system", content: "", sections: { rules: "<rules>\nNew\n</rules>" }, toolsRemoved: [{ name: "gone" }] },
  { role: "assistant", content: [{ type: "thinking", thinking: "Hm" }, { type: "toolCall", id: "t1", name: "read", arguments: { path: "a.txt" } }] },
  { role: "toolResult", toolCallId: "t1", toolName: "read", content: [...text("Hello"), { type: "image" }] },
  { role: "bashExecution", command: "secret", output: "", excludeFromContext: true },
  { role: "assistant", content: text("Done") },
];

test("the context has its parts with their text, as the last system message left them", async () => {
  const { parts } = await createPi().tellContext(FULL_CONTEXT, { tokens: 1000, contextWindow: 5000 });
  const seen = Object.fromEntries(parts.map(({ kind, items }) => [kind, items.map(({ name, text }) => [name, text])]));
  assert.deepEqual(seen.files, [["/shop/AGENTS.md", "Use tabs."]]);
  assert.equal(seen.skills[0][0], "fix");
  assert.equal(parts.find(({ kind }) => kind === "skills").items[0].detail, 'Use for "bugs"');
  assert.deepEqual(seen.tools.map(([name]) => name), ["read"]);
  assert.deepEqual(seen.prompt.slice(0, 2), [["Base prompt", "You help."], ["rules", "<rules>\nNew\n</rules>"]]);
  assert.deepEqual(seen.talk, [["user", "Look"], ["thinking", "Hm"], ["read", '{"path":"a.txt"}'], ["assistant", "Done"]]);
  assert.deepEqual(seen.results, [["read", "Hello"]]);
  const [result] = parts.find(({ kind }) => kind === "results").items;
  assert.equal(result.detail, "a.txt");
  // A picture counts, although it has no text.
  assert.ok(result.tokens > 500, String(result.tokens));
});

test("the sizes of the parts add up to the total that Pi knows", async () => {
  const sum = ({ parts }) => parts.flatMap(({ items }) => items).reduce((all, { tokens }) => all + tokens, 0);
  for (const tokens of [7, 1000, 123_457]) {
    const report = await createPi().tellContext(FULL_CONTEXT, { tokens, contextWindow: 200_000 });
    assert.deepEqual([report.used, report.size, sum(report)], [tokens, 200_000, tokens]);
  }
  // Pi does not know the total between a compaction and the next answer.
  const report = await createPi().tellContext(FULL_CONTEXT, { tokens: null, contextWindow: 200_000 });
  assert.equal(report.used, null);
  assert.ok(sum(report) > 1000);
});

test("an empty session has no parts", async () => {
  assert.deepEqual(await createPi().tellContext([], { tokens: 0, contextWindow: 9 }), { used: 0, size: 9, parts: [] });
});

test("an agent on a Windows without Bash gets PowerShell, unless the user chose the tools", () => {
  const ALL = ["read", "bash", "powershell", "edit", "write"];
  const toolsAfter = (active, shells, all = ALL) => {
    useShellThatIsThere({
      getActiveTools: () => active,
      getAllTools: () => all.map((name) => ({ name })),
      setActiveTools: (names) => { active = names; },
    }, { hasBash: false, hasPowerShell: true, ...shells });
    return active;
  };
  const usual = ["read", "bash", "edit", "write"];
  assert.deepEqual(toolsAfter(usual), ["read", "edit", "write", "powershell"]);
  assert.deepEqual(toolsAfter(usual, { hasBash: true }), usual);
  assert.deepEqual(toolsAfter(usual, { hasPowerShell: false }), usual);
  assert.deepEqual(toolsAfter(["read"]), ["read"]);
  assert.deepEqual(toolsAfter(usual, {}, usual), usual);
});
