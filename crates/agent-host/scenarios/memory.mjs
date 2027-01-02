// What the chats of a project know from each other through `circus memory`.
import { randomUUID } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { equal, includes, pause } from "./checks.mjs";
import { allowed } from "./helpers.mjs";
import { Talk, updateOf } from "./talk.mjs";
import { terminalOf } from "./terminal.mjs";

export const memoryScenarios = {
  "memory: a new chat finds a decision": async (talk) => {
    await inProject(talk, "bakery");
    await allowed(talk, () =>
      talk.turn(
        "We decided today: orders leave only on Tuesdays, because the carrier comes only then. Ada said so in the meeting. " +
          "The other chats of this project must know it later. Do not write it into a file.",
      ),
    );
    const { records } = await talk.host.json("GET", "/memory");
    equal(records.length, 1);
    equal(records[0].project, "bakery");
    equal(records[0].kind, "decision");
    includes(records[0].summary, "Tuesday");
    includes(records[0].text, "Ada");
    const { agent, sessionId: session } = talk;
    const notes = await talk.host.json("GET", `/entries?${new URLSearchParams({ agent, session, type: "memory" })}`);
    equal(notes.at(-1).data.number, records[0].number);

    const other = new Talk(talk.host, talk.profile, talk.folder);
    await other.open();
    await inProject(other, "bakery");
    const before = talk.host.last;
    await allowed(other, () => other.turn("On which day do orders leave, and why? Look up what we decided. Answer in English."));
    includes(other.lastAnswer(before), "Tuesday");
    // The instructions of an agent name the command too.
    const steps = talk.host.lines.filter((line) => line.seq > before && updateOf(line)?.rawInput);
    equal(steps.some((line) => JSON.stringify(updateOf(line).rawInput).includes("circus memory s")), true);
    await other.call("session/close", { sessionId: other.sessionId });
  },

  "memory: every change of a record": async (talk) => {
    await inProject(talk, "garden");
    await allowed(talk, () =>
      talk.turn(
        "Use only `circus memory` for this, one step after the other. Store the fact that the roses need water on Mondays in a " +
          "new catalog plants. Correct the record: they need it on Fridays. Move it to a new catalog flowers. Delete it. " +
          "Undo the deletion. Then say done.",
      ),
    );
    const { catalogs, records } = await talk.host.json("GET", "/memory");
    const [record, ...others] = records.filter(({ project }) => project === "garden");
    equal(others.length, 0);
    includes(record.summary, "Friday");
    equal(catalogs.find(({ id }) => id === record.catalog).name, "flowers");
    const steps = await talk.host.json("GET", `/memory/steps?number=${record.number}`);
    const { sessionId } = talk;
    equal(steps.every(({ by }) => by.session === sessionId), true);
    // One command can correct and move.
    const told = steps.map(({ what }) => what).reverse().join();
    if (!/^added,(corrected,)*moved,deleted,undone$/.test(told)) throw new Error(`The steps are ${told}`);
    includes((await talk.host.hcAs(await terminalOf(talk), "memory", "search", "rose")).records[0].name.toLowerCase(), "rose");
  },

  // MEMORY_MODEL names another decision model of `circus memory model`. Each message goes to its service.
  "memory: records come after a tool": async (talk) => {
    const { host, agent } = talk;
    await inProject(talk, "florist");
    const records = [
      ["Delivery van", "The delivery van of the shop is parked in bay 4711 behind the bakery"],
      ["Tulips", "Tulips come from a grower in Lisse"],
    ];
    const terminal = await terminalOf(talk);
    for (const [name, summary] of records) {
      const draft = { catalog: "shop", about: "How the shop works", name, summary, kind: "fact" };
      await host.json("POST", "/memory/add", { terminal, ...draft });
    }
    const { models } = await host.hc("memory", "model");
    const model = process.env.MEMORY_MODEL ?? models.find(({ id, isReady }) => isReady && id !== "local")?.id;
    if (!model) throw new Error("There is no decision model with a key or a login");
    await host.hc("memory", "model", model);
    await localModel(host);
    if (agent === "codex") {
      // Codex reads the trust for the hook when it starts, and the choice of the model gives it.
      await talk.open();
      await inProject(talk, "florist");
    }

    // The hook of a project goes on to run beside the one of Circus.
    const ran = join(talk.folder, "own-hook.txt");
    if (agent === "claude") {
      mkdirSync(join(talk.folder, ".claude"), { recursive: true });
      const hook = { type: "command", command: `echo ran >> '${ran}'` };
      writeFileSync(join(talk.folder, ".claude/settings.json"), JSON.stringify({ hooks: { PostToolUse: [{ hooks: [hook] }] } }));
    }
    const session = talk.sessionId;
    const before = host.last;
    // The search ends while the command runs.
    await allowed(talk, () =>
      talk.turn(
        "First run the shell command `sleep 8; echo ready`, and wait for its end. Then answer in one sentence: where is our " +
          "delivery van parked? If you do not know it, say so and search nowhere.",
      ),
    );
    const notes = await host.json("GET", `/entries?${new URLSearchParams({ agent, session, type: "memory_recall" })}`);
    const told = notes.map(({ data }) => (data.isLate ? "late" : (data.records?.map(({ name }) => name) ?? data)));
    equal(JSON.stringify(told), '[["Delivery van"]]');
    includes(talk.lastAnswer(before), "4711");
    const isShown = (line) => /^(user_message|tool_call)/.test(updateOf(line)?.sessionUpdate);
    const shown = JSON.stringify(host.lines.filter((line) => line.seq > before && isShown(line)));
    includes(shown, "parked?");
    includes(shown, "ready");
    equal(/4711|These records/.test(shown), false);
    if (agent === "claude") includes(readFileSync(ran, "utf8"), "ran");
    await host.hc("memory", "model", "none");
  },
};

/** The first run downloads it. */
async function localModel(host) {
  for (;;) {
    const { local } = await host.hc("memory", "model");
    if (local.state === "ready") return;
    if (local.state === "failed") throw new Error(local.reason);
    await pause(1);
  }
}

/** Puts the chat into this project of the list, as a window does. */
export async function inProject({ host, agent, sessionId }, project) {
  const { rows } = await host.json("GET", "/list");
  const isKnown = (id) => rows.some((row) => row.id === id);
  const chat = `chat-${sessionId}`;
  const place = isKnown(chat)
    ? { op: "move", id: chat, parent: project }
    : { op: "add", id: chat, kind: "chat", parent: project, fields: {}, identity: JSON.stringify(["", agent, sessionId]) };
  const add = { op: "add", id: project, kind: "project", fields: { name: project } };
  const changes = isKnown(project) ? [place] : [add, place];
  const { results } = await host.json("POST", "/list/changes", { id: randomUUID(), name: "scenario", changes });
  const skipped = results.find((result) => result.skipped);
  if (skipped) throw new Error(`The list did not take the chat: ${skipped.skipped}`);
}
