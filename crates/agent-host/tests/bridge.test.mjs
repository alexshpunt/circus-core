// The half of Circus in Pi hands the instructions of its extensions to the agent. tests/extensions.rs runs this.
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import bridge from "../src/extensions/bridge.js";

/** Plays a Pi that loads its extensions again with each call of load. */
function createPi() {
  let commands, listeners, events;
  const entries = [], statuses = [];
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
    statuses,
    declareVoice: (voice) => events.get("circus:voice")(voice),
    start: (mode) => listeners.get("session_start")({}, { mode, ui }),
    write: (source, text) => listeners.get("input")({ source, text }),
    startMessage: (role, text, timestamp) =>
      listeners.get("message_start")({ message: { role, content: [{ type: "text", text }], timestamp } }),
    fork: (entry, ctx) => commands.get("circus-fork")(JSON.stringify({ entry }), ctx),
    rewind: (entry, ctx) => commands.get("circus-rewind")(JSON.stringify({ entry }), ctx),
    turn: (name, on, instructions) => commands.get("circus-switch")(JSON.stringify({ name, on, instructions })),
    toModel: (messages) => listeners.get("context")({ messages })?.messages ?? messages,
    sectionsAfter(sections) {
      const systemPromptOptions = { sections: { ...sections } };
      listeners.get("before_agent_start")({ systemPromptOptions });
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
  const yes = ["circus:voice", '{"message":true}'], no = ["circus:voice", undefined];
  const pi = createPi();
  pi.declareVoice({ message: true });
  assert.deepEqual(pi.statuses, [], "nobody listens yet");
  pi.start("rpc");
  pi.declareVoice({ message: false });
  pi.load();
  pi.start("rpc");
  assert.deepEqual(pi.statuses, [yes, no, no]);
});

test("a new host learns again that an extension takes voice messages", async () => {
  const pi = createPi();
  pi.start("rpc");
  pi.declareVoice({ message: true });
  pi.statuses.length = 0;
  await pi.turn("board", true, "");
  assert.deepEqual(pi.statuses, [["circus:voice", '{"message":true}']]);
});

test("a terminal shows no status line about the voice", () => {
  const pi = createPi();
  pi.start("tui");
  pi.declareVoice({ message: true });
  assert.deepEqual(pi.statuses, []);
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
