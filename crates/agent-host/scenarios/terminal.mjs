// The chat from outside: Herdr Core and other agents reach it with `circus`.
import { execFile } from "node:child_process";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { promisify } from "node:util";
import { equal, includes, pause, until } from "./checks.mjs";
import { scenarios } from "./scenarios.mjs";
import { updateOf } from "./talk.mjs";

const run = promisify(execFile);

export const terminalScenarios = {
  "circus: title and state": async (talk) => {
    await talk.turn("Reply with the single word: ready");
    const { app, state, title } = await status(talk);
    equal(app, talk.agent);
    equal(state, "idle");
    if (!title) throw new Error("No title");

    const accepted = await talk.answer(await talk.prompt("Run the shell command `sleep 4`. Then say ready."));
    await until("working", async () => (await status(talk)).state === "working", 3);
    await hc(talk, "wait");
    equal((await status(talk)).state, "idle");
    await talk.idle(accepted.seq);
  },

  "circus: a command in the background": async (talk) => {
    let before = talk.host.last;
    const lists = (test) => (update) => update.background && test(update.background.map(({ terminalId }) => terminalId));
    await talk.turn(
      // Codex likes to add `&`. The command leaves its terminal then, and nobody sees it.
      "Start the shell command `for i in $(seq 600); do echo tick $i; sleep 1; done` with your shell tool and leave it " +
        "running in the background. Do not add `&` or `nohup`. Do not wait for its end and do not stop it. Then say started.",
    );
    const state = updateOf(await talk.update("state_update", before, lists((ids) => ids.length === 1)));
    const [{ terminalId }] = state.background;
    const isIt = (update) => update.terminalId === terminalId;
    const told = updateOf(await talk.update("terminal_update", before, isIt));
    if (!told.capabilities?.cancel) return;

    before = talk.host.last;
    const stopped = await talk.call("terminal/cancel", { sessionId: talk.sessionId, terminalId });
    equal(stopped.error, undefined);
    await talk.update("terminal_update", before, (update) => isIt(update) && !!update.exitStatus);
    await talk.update("state_update", before, lists((ids) => ids.length === 0));
    // The agent works on.
    before = talk.host.last;
    await talk.turn("Reply with the single word: pear");
    includes(talk.lastAnswer(before).toLowerCase(), "pear");
  },

  "circus: question": async (talk) => {
    talk.thinks = 5;
    const isBlocked = async () => (await status(talk)).state === "blocked";
    await Promise.all([scenarios.question(talk), until("blocked", isBlocked, 60)]);
    talk.thinks = 0;
    equal((await status(talk)).state, "idle");
  },

  "circus: message to an idle chat": async (talk) => {
    const before = talk.host.last;
    const { wait } = await hc(talk, "send", "--wait", "Reply with the single word: pear");
    equal(wait.status, "idle");
    await talk.idle(before);
    equal(messages(talk, before, "pear"), 1);
    includes(talk.lastAnswer(before), "pear");
    includes(await screen(talk), "Reply with the single word: pear");
  },

  "circus: message to a working chat": async (talk) => {
    const before = talk.host.last;
    await talk.prompt("Run the shell command `sleep 6`. Then say done.");
    await talk.update("tool_call_update", before);
    await hc(talk, "send", "Also say the word plum.");
    await hc(talk, "wait");
    await talk.idle(before);
    equal(messages(talk, before, "plum"), 1);
    includes(talk.lastAnswer(before).toLowerCase(), "plum");
  },

  "circus: restart of the host while a message waits": async (talk) => {
    const before = talk.host.last;
    await talk.prompt("Run the shell command `sleep 20`. Then say done.");
    await talk.update("tool_call_update", before);
    await hc(talk, "send", "Also say the word fig.");
    // The host has to pass the message on first.
    await pause(2);
    await talk.host.close();
    await talk.host.start();
    await talk.resume();
    await hc(talk, "wait");
    await pause(2);
    const start = talk.host.last;
    await talk.resume();
    // The replay has everything that the agent got.
    equal(messages(talk, start, "fig"), 1);
  },

  "circus: interrupt": async (talk) => {
    const before = talk.host.last;
    await talk.prompt("Run the shell command `sleep 40`. Then say late.");
    await talk.update("tool_call_update", before);
    await pause(2);
    const { outcome } = await hc(talk, "interrupt");
    equal(outcome, "stopped");
    await talk.idle(before);
    await hc(talk, "send", "--wait", "Reply with the single word: next");
    includes(talk.lastAnswer(before), "next");
  },

  "circus: message without a host": async (talk) => {
    await talk.host.close();
    await hc(talk, "send", "Reply with the single word: melon");
    await pause(3);
    equal((await status(talk)).state, "idle");
    const before = talk.host.last;
    await talk.host.start();
    // The keeper has the message, so the host opens the session without the interface.
    const shown = await talk.host.until("message", (line) => line.seq > before && isMessage(line, "melon"));
    await talk.idle(shown.seq);
    await talk.resume();
    equal(messages(talk, before, "melon"), 1);
    includes(talk.lastAnswer(before), "melon");
  },

  "circus: sleep, wake and restart": async (talk) => {
    // The core lets no chat sleep while its programs run.
    await hc(talk, "wait", "--children", "all");
    await hc(talk, "send", "--wait", "Remember the word walnut. Reply with the single word: ok");
    const before = talk.host.last;
    await talk.host.close();
    await hc(talk, "sleep");
    await hc(talk, "wake");
    await hc(talk, "restart");
    await talk.host.start();
    await hc(talk, "send", "--wait", "Which word did I ask you to remember? One word.");
    includes(talk.lastAnswer(before).toLowerCase(), "walnut");
  },

  "circus: program of the agent": async (talk) => {
    const { startsTerminals, works } = talk.profile;
    // The core keeps a finished terminal and its name for a while.
    const child = `circus-child-${talk.sessionId.slice(-6).toLowerCase()}`;
    if (startsTerminals) await talk.set(...startsTerminals);
    await talk.turn(`Run this exact shell command: \`circus run --bg --name ${child} sleep 8\`. Then say started.`);
    if (startsTerminals) await talk.set(...works);
    const { address } = await hc(talk, "get");
    // Pi can run its shell in a terminal too, and then the program is a child of that one.
    let parent = child;
    while (parent && parent !== address) parent = JSON.parse((await run("circus", ["get", parent, "--json"])).stdout).parent;
    equal(parent, address);
    await hc(talk, "wait", "--children", "all");
  },
};

export async function terminalOf(talk) {
  const start = await readFile(join(talk.sessions, `${talk.sessionId}.start`), "utf8");
  return JSON.parse(start).terminal;
}

/** Runs a command of the core for the terminal of the chat. */
async function hc(talk, command, ...rest) {
  const { stdout } = await run("circus", [command, await terminalOf(talk), ...rest, "--json"]);
  return JSON.parse(stdout);
}

const status = async (talk) => (await hc(talk, "get")).status;

async function screen(talk) {
  const { stdout } = await run("circus", ["read", await terminalOf(talk), "--lines", "200"]);
  return stdout;
}

/** Whether the line shows a message of the user with this word. An agent sends it whole or in chunks. */
export function isMessage(line, word) {
  const { sessionUpdate, content } = updateOf(line) ?? {};
  return Boolean(sessionUpdate?.startsWith("user_message")) && JSON.stringify(content).includes(word);
}

/** How many messages of the user with this word the interface shows. */
function messages(talk, after, word) {
  const shown = talk.host.lines.filter((line) => line.seq > after && isMessage(line, word));
  return new Set(shown.map((line) => updateOf(line).messageId)).size;
}
