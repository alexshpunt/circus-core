// The half of Circus in Pi hands the instructions of its extensions to the agent. tests/extensions.rs runs this.
import assert from "node:assert/strict";
import test from "node:test";
import bridge from "../src/extensions/bridge.js";

/** Plays a Pi that loads its extensions again with each call of load. */
function createPi() {
  let commands, listeners;
  const load = () => {
    commands = new Map();
    listeners = new Map();
    bridge({
      registerCommand: (name, { handler }) => commands.set(name, handler),
      on: (name, listener) => listeners.set(name, listener),
      events: { emit() {} },
    });
  };
  load();
  return {
    load,
    turn: (name, on, instructions) => commands.get("circus-switch")(JSON.stringify({ name, on, instructions })),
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
