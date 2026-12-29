// What we try with every agent. The page "Protocol: how we work" of the map lists the same scenarios.
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { pause } from "./checks.mjs";
import { redSquare } from "./picture.mjs";
import { Talk, updateOf } from "./talk.mjs";

const COUNT = "Count from 1 to 400, one number per line. Do not use tools.";

export const scenarios = {
  "short answer": (talk) => talk.turn("Reply with the single word: ready"),

  "long answer with thinking": (talk) =>
    talk.turn(
      "Do not use tools. A snail climbs 3 m by day and slips 2 m by night in a 10 m well. " +
        "Think about the day when it leaves. Then explain the answer in about 200 words with a small table.",
    ),

  "read and change a file": async (talk) => {
    await writeFile(join(talk.folder, "note.txt"), "first\none\nlast\n");
    await talk.turn(
      "Read note.txt. Replace the word one with two in it with your edit tool. Create second.txt with the word three. " +
        "Then read missing.txt, which does not exist. Then say done.",
    );
  },

  "long command with output": (talk) =>
    talk.turn(
      "Run this exact shell command one time and wait for its end: " +
        "`for i in 1 2 3 4 5 6; do echo line $i; sleep 1; done; echo problem >&2; exit 3`. Then tell me the exit code.",
    ),

  "permission: allowed": (talk) => asksFirst(talk, "allow_once", "allowed.txt"),

  "permission: refused": (talk) => asksFirst(talk, "reject_once", "refused.txt"),

  question: async (talk) => {
    const { asksQuestions, endsQuestions } = talk.profile;
    if (asksQuestions) await talk.set(...asksQuestions);
    await talk.turn("Use your tool for questions to the user to ask me one question: blue or green? Then repeat my answer.");
    if (endsQuestions) await talk.set(...endsQuestions);
  },

  "stop in an answer": async (talk) => {
    const accepted = await talk.answer(await talk.prompt(COUNT));
    await talk.update("agent_message_chunk", accepted.seq);
    await pause(0.5);
    await stop(talk);
  },

  "stop in a command": async (talk) => {
    const accepted = await talk.answer(await talk.prompt("Run the shell command `sleep 30; echo late` and wait for its end."));
    // Claude Code reports a running command as pending, so the command itself is the only common sign.
    await talk.update("tool_call_update", accepted.seq, (update) => update.rawInput?.command);
    await pause(3);
    await stop(talk);
  },

  "message while it works": async (talk) => {
    const first = await talk.answer(await talk.prompt("Run the shell command `sleep 5; echo first`. Then say first."));
    await talk.update("tool_call_update", first.seq);
    const second = await talk.answer(await talk.prompt("Now say second."));
    if (!second.error) await talk.idle(second.seq);
  },

  "message during an answer": async (talk) => {
    const first = await talk.answer(await talk.prompt("Write 150 words about snails. Do not use tools."));
    await talk.update("agent_message_chunk", first.seq);
    const second = await talk.answer(await talk.prompt("Now say second."));
    if (!second.error) await talk.idle(second.seq);
  },

  "message taken back": async (talk) => {
    const first = await talk.answer(await talk.prompt("Run the shell command `sleep 5; echo kept`. Then say kept."));
    await talk.update("tool_call_update", first.seq);
    const second = await talk.prompt("Now say dropped.");
    await pause(1);
    await talk.notify("$/cancel_request", { requestId: second });
    await talk.answer(second);
    await talk.idle(first.seq);
    await pause(1);
  },

  "stop with a waiting message": async (talk) => {
    const first = await talk.answer(await talk.prompt("Run the shell command `sleep 30; echo late` and wait for its end."));
    await talk.update("tool_call_update", first.seq);
    const second = await talk.prompt("Now say waited.");
    await pause(1);
    await stop(talk);
    await talk.answer(second);
    await pause(3);
  },

  subagent: (talk) =>
    talk.turn("Start one subagent with this task: run the shell command `echo child` and report its output. Wait for it, then repeat its report."),

  "background work": async (talk) => {
    await talk.turn(
      "Start the shell command `sleep 8; echo woke` in the background with your own background option, not with &. " +
        "Do not wait for it. End your answer at once.",
    );
    await pause(20);
  },

  "change of model": async (talk) => {
    const { options, otherModel } = talk.profile;
    await talk.set("model", otherModel);
    await pause(1);
    await talk.set("model", options.model);
    await talk.turn("Reply with the single word: back");
  },

  "unknown model": (talk) => talk.set("model", "no-such-model"),

  picture: (talk) =>
    talk.turn([
      { type: "text", text: "Which color is this picture? One word, no tools." },
      { type: "image", mimeType: "image/png", data: redSquare() },
    ]),

  compaction: (talk) => talk.turn("/compact"),

  title: (talk) => talk.call("session/set_title", { sessionId: talk.sessionId, title: "Scenarios" }),

  fork: async (talk) => {
    const parent = talk.sessionId;
    const forked = await talk.call("session/fork", { sessionId: parent, cwd: talk.folder, mcpServers: [] });
    if (forked.error) return;
    talk.sessionId = forked.result.sessionId;
    // Codex gives a fork the default model, not the model of its parent.
    for (const [option, value] of Object.entries(talk.profile.options)) await talk.set(option, value);
    await talk.turn("Which color did the picture have? One word, no tools.");
    await talk.call("session/close", { sessionId: talk.sessionId });
    talk.sessionId = parent;
  },

  "fork from an earlier answer": async (talk) => {
    const parent = talk.sessionId;
    const cursorAfter = async (word) => {
      const before = talk.host.last;
      await talk.turn(`Remember the word ${word}. No tools. Reply only: ok.`);
      const line = await talk.update("cursor_update", before, (update) => update.anchor.position === "after");
      return updateOf(line).cursorId;
    };
    const cursorId = await cursorAfter("plum");
    await cursorAfter("fig");
    const forked = await talk.call("session/fork", { sessionId: parent, cwd: talk.folder, mcpServers: [], cursorId });
    if (forked.error) throw new Error(JSON.stringify(forked.error));
    talk.sessionId = forked.result.sessionId;
    for (const [option, value] of Object.entries(talk.profile.options)) await talk.set(option, value);
    const before = talk.host.last;
    await talk.turn("Which words did I ask you to remember? No tools. Only the words.");
    const answer = talk.lastAnswer(before);
    await talk.call("session/close", { sessionId: talk.sessionId });
    talk.sessionId = parent;
    if (!/plum/i.test(answer) || /fig/i.test(answer)) throw new Error(`The copy does not end with the answer: ${answer}`);
  },

  rewind: async (talk) => {
    const placeBefore = async (word) => {
      const before = talk.host.last;
      await talk.turn(`Remember the word ${word}. No tools. Reply only: ok.`);
      const isPlace = (update) => update.anchor?.position === "before" && update.capabilities?.rewind;
      return updateOf(await talk.update("cursor_update", before, isPlace)).cursorId;
    };
    await placeBefore("plum");
    const cursorId = await placeBefore("fig");
    const start = talk.host.last;
    const rewound = await talk.call("session/rewind", { sessionId: talk.sessionId, cursorId });
    if (rewound.error) throw new Error(JSON.stringify(rewound.error));
    await talk.update("session_rewound", start, (update) => update.cursorId === cursorId);
    const before = talk.host.last;
    await talk.turn("Which words did I ask you to remember? No tools. Only the words.");
    const answer = talk.lastAnswer(before);
    if (!/plum/i.test(answer) || /fig/i.test(answer)) throw new Error(`The agent did not go back: ${answer}`);
  },

  "fork in a command": async (talk) => {
    const parent = talk.sessionId;
    // Pi with many extensions needs almost half a minute to start its copy.
    const working = await talk.answer(
      await talk.prompt("The secret word is plum. Run the shell command `sleep 50; echo late` and wait for its end. Then say parent."),
    );
    await talk.update("tool_call_update", working.seq, (update) => update.rawInput?.command);
    await pause(3);
    const forked = await talk.call("session/fork", { sessionId: parent, cwd: talk.folder, mcpServers: [] });
    if (forked.error) throw new Error(JSON.stringify(forked.error));
    talk.sessionId = forked.result.sessionId;
    for (const [option, value] of Object.entries(talk.profile.options)) await talk.set(option, value);
    const before = talk.host.last;
    await talk.turn("You are a copy now, the original waits for the command. Do not use tools. Reply only with the secret word.");
    const answer = talk.lastAnswer(before);
    const isEnded = talk.host.lines.some(
      (line) => line.seq > working.seq && line.message?.params?.sessionId === parent && updateOf(line)?.state === "idle",
    );
    await talk.call("session/close", { sessionId: talk.sessionId });
    talk.sessionId = parent;
    await talk.idle(working.seq);
    if (isEnded) throw new Error("The original ended its turn before the answer of the copy");
    if (!/plum/i.test(answer)) throw new Error(`The copy does not know the message of the running turn: ${answer}`);
    const end = talk.lastAnswer(working.seq);
    if (!/parent/i.test(end)) throw new Error(`The original did not finish its turn: ${end}`);
  },

  "restart, then the old history": async (talk) => {
    await talk.host.stopAgent(talk.agent);
    await talk.call("session/list", { cwd: talk.folder });
    await talk.resume();
    await pause(2);
  },

  "work after the restart": (talk) => talk.turn("Which word did note.txt get instead of one? One word, no tools."),

  "restart of the host in an answer": async (talk) => {
    const accepted = await talk.answer(await talk.prompt(COUNT));
    await talk.update("agent_message_chunk", accepted.seq);
    await pause(0.5);
    await talk.host.restart();
    const before = talk.host.last;
    await talk.resume();
    await talk.idle(before);
    countsTo400(talk.lastAnswer(before));
  },

  "whole answer without a host": async (talk) => {
    const accepted = await talk.answer(await talk.prompt(COUNT));
    await talk.update("agent_message_chunk", accepted.seq);
    await talk.host.restart(30);
    const before = talk.host.last;
    await talk.resume();
    await talk.idle(before);
    countsTo400(talk.lastAnswer(before));
  },

  "restart of the host before a permission": async (talk) => {
    const { asksFirst: careful, asksAlways, works } = talk.profile;
    if (!careful && !asksAlways) return;
    if (careful) await talk.set(...careful);
    talk.permission = undefined;
    const isQuestion = (line) => line.message?.method === "session/request_permission";
    const start = talk.host.last;
    await talk.prompt("Create the file late.txt with the word yes. Use your tool for file edits, not the shell. Ask for the permission if you need one.");
    await talk.host.until("permission", (line) => line.seq > start && isQuestion(line));
    await talk.host.restart();
    const before = talk.host.last;
    talk.permission = "allow_once";
    await talk.resume();
    await talk.idle(before);
    const written = await readFile(join(talk.folder, "late.txt"), "utf8");
    if (written.trim() !== "yes") throw new Error(`late.txt has ${written}`);
    if (works) await talk.set(...works);
  },

  "end of another chat in an answer": async (talk) => {
    const other = new Talk(talk.host, talk.profile, talk.folder);
    await other.open();
    const before = talk.host.last;
    const accepted = await talk.answer(await talk.prompt(COUNT));
    await talk.update("agent_message_chunk", accepted.seq);
    await talk.call("session/close", { sessionId: other.sessionId });
    await talk.idle(before);
    countsTo400(talk.lastAnswer(before));
  },

  "unknown session": (talk) =>
    talk.call("session/resume", { sessionId: "00000000-0000-7000-8000-000000000000", cwd: talk.folder, mcpServers: [] }),
};

function countsTo400(answer) {
  const numbers = answer.match(/\d+/g)?.map(Number) ?? [];
  const wrong = numbers.findIndex((number, index) => number !== index + 1);
  if (wrong >= 0) throw new Error(`${numbers[wrong]} stands in the place of ${wrong + 1}`);
  if (numbers.length !== 400) throw new Error(`The answer ends at ${numbers.length}: ${JSON.stringify(answer.slice(0, 200))}`);
}

async function asksFirst(talk, permission, file) {
  const { asksFirst: careful, asksAlways, works } = talk.profile;
  if (!careful && !asksAlways) return;
  if (careful) await talk.set(...careful);
  talk.permission = permission;
  await talk.turn(`Create the file ${file} with the word yes. Ask for the permission if you need one. If I refuse, say so and stop.`);
  talk.permission = "allow_once";
  if (works) await talk.set(...works);
}

async function stop(talk) {
  const after = talk.host.last;
  await talk.notify("session/cancel", { sessionId: talk.sessionId });
  await talk.idle(after);
  await pause(1);
}
