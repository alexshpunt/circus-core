// Agents that work with files and commands only through codemode: node crates/agent-host/scenarios/run.mjs codex codemode
import { spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { equal, includes } from "./checks.mjs";
import { updateOf } from "./talk.mjs";

const PARENT = "app.circus/parentToolCallId";
/** The kinds of the calls that a script makes in place of the agent. */
const REPLACED = ["read", "edit", "delete", "move", "search", "execute"];

/** Without the other programs, which are large. Call it before the start of the host. */
export async function installCodemode(folder) {
  const installer = fileURLToPath(new URL("../src/programs/install.mjs", import.meta.url));
  // The installer ends with its input.
  const process = spawn("node", [installer, join(folder, "programs"), "codemode"], { stdio: ["pipe", "inherit", "inherit"] });
  const [code] = await once(process, "exit");
  equal(code, 0);
}

export const codemodeScenarios = {
  "read, change and run": async (talk) => {
    await writeFile(join(talk.folder, "note.txt"), "first\none\nlast\n");
    await onlyThroughScripts(talk, () =>
      talk.turn(
        "Read note.txt. Replace the word one with two in it. Create second.txt with the word three. " +
          "Then run the shell command `sleep 1; cat note.txt second.txt > both.txt`. Then say done.",
      ),
    );
    equal(await fileOf(talk, "both.txt"), "first\ntwo\nlast\nthree");
  },

  "a helper of the agent": async (talk) => {
    await onlyThroughScripts(talk, () =>
      talk.turn(
        "Start one subagent with your tool for subagents and wait for it. Its task: create the file helper.txt with the " +
          "word helped. Do not create the file yourself. If you have no such tool, say NO SUBAGENTS and create the file.",
      ),
      // OpenCode tells nothing about the work of its helpers, and they can go on after the turn.
      { isHidden: talk.agent === "opencode" },
    );
    for (let i = 0; i < 60 && !existsSync(join(talk.folder, "helper.txt")); i++) await sleep(500);
    equal(await fileOf(talk, "helper.txt"), "helped");
  },

  "the end of a command after the turn": async (talk) => {
    await toldLater(talk, "Then end your turn at once.", "sleep 15");
  },

  "the end of a command during the work": async (talk) => {
    await toldLater(talk, "Then write a story of 600 words about a lighthouse, without a tool.", "sleep 6");
  },

  "restart of the host": async (talk) => {
    const before = talk.host.last;
    const id = await talk.prompt("Run the shell command `sleep 8; echo late > late.txt` in one call and wait for its end. Then say done.");
    await talk.answer(id);
    await talk.host.until("call of the script", (line) => line.seq > before && updateOf(line)?._meta?.[PARENT]);
    await talk.host.restart();
    const after = talk.host.last;
    await talk.resume();
    await talk.idle(after);
    equal(await fileOf(talk, "late.txt"), "late");
    await onlyThroughScripts(talk, () => talk.turn("Create after-host.txt with the word yes."));
    equal(await fileOf(talk, "after-host.txt"), "yes");
  },

  "restart of the agent": async (talk) => {
    await talk.host.stopAgent(talk.agent);
    await talk.resume();
    await onlyThroughScripts(talk, () => talk.turn("Create after-agent.txt with the word yes."));
    equal(await fileOf(talk, "after-agent.txt"), "yes");
  },

  "a broken program": async (talk) => {
    await writeFile(join(talk.programs, "codemode"), "#!/bin/sh\necho 'broken on purpose' >&2\nexit 1\n");
    await talk.host.stopAgent(talk.agent);
    const before = talk.host.last;
    await talk.resume();
    const notice = await talk.update("notice", before);
    includes(updateOf(notice).description, "broken on purpose");
    // The earlier calls came again with the session.
    const opened = talk.host.last;
    await talk.turn("Create own-tools.txt with the word yes. Your tools changed: use the ones that you have now.");
    equal(await fileOf(talk, "own-tools.txt"), "yes");
    equal(callsAfter(talk, opened).some(({ parent }) => parent), false);
  },
};

/** The end of a background command comes as a message of the program, and the agent works on with it. */
async function toldLater(talk, rest, wait) {
  const before = talk.host.last;
  await onlyThroughScripts(talk, () =>
    talk.turn(
      `Start the shell command \`${wait}; echo secret-$((40 + 2))\` with background: true. Do not wait for its end and do not ` +
        `look at it. ${rest} As soon as you learn that the command ended, answer with its output.`,
    ),
  );
  // Some agents tell a message in one piece, others in chunks.
  const noticeOf = (line) => {
    const update = line.seq > before && updateOf(line);
    if (!update || !update.sessionUpdate.startsWith("user_message")) return;
    const content = JSON.stringify(update.content);
    return content?.includes('<hc from=\\"Codemode\\">') ? { id: update.messageId, content } : undefined;
  };
  const line = await talk.host.until("notice of codemode", (line) => noticeOf(line));
  includes(noticeOf(line).content, "secret-42");
  for (let i = 0; i < 120 && !talk.lastAnswer(line.seq).includes("secret-42"); i++) await sleep(500);
  includes(talk.lastAnswer(before), "secret-42");
  // A second notice of the same end would come now.
  await sleep(3000);
  equal(new Set(talk.host.lines.flatMap((line) => noticeOf(line)?.id ?? [])).size, 1);
}

const fileOf = async (talk, name) => (await readFile(join(talk.folder, name), "utf8")).trim();

/** An agent that changed its tools could have them next to codemode, and nobody would see it. */
async function onlyThroughScripts(talk, work, { isHidden = false } = {}) {
  const before = talk.host.last;
  await work();
  const calls = callsAfter(talk, before);
  if (!isHidden && !calls.some(({ parent }) => parent)) throw new Error("No call of a script came");
  const own = calls.filter(({ parent, isScript, kind }) => !parent && !isScript && REPLACED.includes(kind));
  if (own.length) throw new Error(`The agent has tools of its own: ${own.map(({ title }) => title).join(", ")}`);
}

function callsAfter(talk, before) {
  const calls = new Map();
  for (const line of talk.host.lines) {
    const update = updateOf(line);
    if (line.seq <= before || update?.sessionUpdate !== "tool_call_update") continue;
    const call = calls.get(update.toolCallId) ?? {};
    calls.set(update.toolCallId, {
      kind: update.kind ?? call.kind,
      title: update.title ?? call.title,
      parent: update._meta?.[PARENT] ?? call.parent,
      isScript: call.isScript || typeof (update.rawInput?.code ?? update.rawInput?.arguments?.code) === "string",
    });
  }
  return [...calls.values()];
}
