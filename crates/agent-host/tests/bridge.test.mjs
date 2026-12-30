// The half of Circus in Pi hands the instructions of its extensions to the agent. tests/extensions.rs runs this.
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import bridge, { useShellThatIsThere } from "../src/extensions/bridge.js";

const sessionOf = (messages) => ({
  buildSessionProjection: () => ({ messages, entries: messages.map((message, id) => ({ sourceEntry: { id }, messages: [message] })) }),
});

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
    async tellContext(messages) {
      const folder = mkdtempSync(join(tmpdir(), "circus-context-")), path = join(folder, "report.json");
      const ctx = { sessionManager: sessionOf(messages), getContextUsage() {}, getSystemPromptOptions: () => ({}) };
      try {
        await commands.get("circus-context")(JSON.stringify({ path }), ctx);
        return JSON.parse(readFileSync(path, "utf8"));
      } finally {
        rmSync(folder, { recursive: true });
      }
    },
    turn: (name, on, instructions) => commands.get("circus-switch")(JSON.stringify({ name, on, instructions }), ctx),
    request(messages) {
      const sent = this.toModel(messages);
      listeners.get("context_with_system")({ messages: sent }, { sessionManager: sessionOf(messages) });
    },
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

test("the report about the context has the words of a recording that only the request had", async () => {
  const folder = mkdtempSync(join(tmpdir(), "circus-voice-"));
  try {
    writeFileSync(join(folder, "a.txt"), "Fix the bug");
    const stored = [{ role: "user", content: `<voice-message path="${join(folder, "a")}.wav"/>`, timestamp: 1 }];
    const pi = createPi();
    assert.equal((await pi.tellContext(stored)).parts[0].items[0].text, stored[0].content, "before the first request");
    pi.request(stored);
    const [item] = (await pi.tellContext(stored)).parts[0].items;
    assert.deepEqual([item.text, item.requestOnly, item.source], ["Fix the bug", "changed", "Circus"]);
  } finally {
    rmSync(folder, { recursive: true });
  }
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
