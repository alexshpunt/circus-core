// What an agent knows about its task after a compaction.
import { mkdir, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { equal, includes, pause } from "./checks.mjs";
import { allowed } from "./helpers.mjs";
import { inProject } from "./memory.mjs";
import { Talk, updateOf } from "./talk.mjs";
import { terminalOf } from "./terminal.mjs";

const PARTS = 14;
const QUESTION = "Which color does the door of the shop get? One word.";

export const taskScenarios = {
  "tasks: the message after a compaction brings the task": async (talk) => {
    await takeTask(talk);
    // Pi never compacts the last 20 000 tokens, so one long message is not enough.
    const long = Array.from({ length: 8 }, (_, part) => numbers(part + 1)).join("\n");
    for (let time = 0; talk.profile.compactsOnlyLong && time < 2; time++) await talk.turn(`Do nothing with these numbers. Reply only: ok\n${long}`);
    const before = talk.host.last;
    await talk.turn("/compact");
    await talk.update("compaction_update", before, ({ status }) => status === "completed");
    // Nobody asked the agent for work.
    await pause(3);
    equal(tasksIn(talk, before).length, 0);
    const asked = talk.host.last;
    await talk.turn(`${QUESTION} Do not use tools.`);
    includes(talk.lastAnswer(asked).toLowerCase(), "walnut");
    equal(tasksIn(talk, asked).length, 1);
    includes(tasksIn(talk, asked)[0], "walnut");
    const shown = talk.host.lines.filter((line) => line.seq > before && updateOf(line)?.sessionUpdate?.startsWith("user_message"));
    equal(shown.some((line) => JSON.stringify(updateOf(line).content).includes("<circus")), false);
  },

  "tasks: a compaction during the work brings the task": async (talk) => {
    for (const [file, content] of Object.entries(talk.profile.compactsEarly)) {
      await mkdir(dirname(join(talk.folder, file)), { recursive: true });
      await writeFile(join(talk.folder, file), content);
    }
    for (let part = 1; part <= PARTS; part++) await writeFile(join(talk.folder, `part-${part}.txt`), numbers(part));
    const chat = new Talk(talk.host, talk.profile, talk.folder);
    chat.sessions = talk.sessions;
    await chat.open();
    await takeTask(chat);
    const before = talk.host.last;
    await allowed(chat, () =>
      chat.turn(
        `Run \`cat part-1.txt\`, then \`cat part-2.txt\` and so on up to \`cat part-${PARTS}.txt\`. Run one command in each step, ` +
          `and never two at once. Do not look at your task with \`circus\`. After the last one answer this: ${QUESTION}`,
      ),
    );
    await chat.update("compaction_update", before, ({ status }) => status === "completed");
    equal(tasksIn(chat, before).length > 0, true);
    includes(chat.lastAnswer(before).toLowerCase(), "walnut");
    await chat.call("session/close", { sessionId: chat.sessionId });
  },
};

/** The chat gets a task that it never read. */
async function takeTask(talk) {
  await inProject(talk, "shop");
  await talk.turn("Reply only: ok");
  const description = "Paint the front of the shop. The door gets the color walnut.";
  await talk.host.hcAs(await terminalOf(talk), "tasks", "new", "Paint the shop", "--description", description, "--take");
}

/** The texts of the task that Circus gave the agent after this line, as a window gets them. */
function tasksIn(talk, after) {
  const lines = talk.host.lines.filter((line) => line.seq > after && line.message?.params?.sessionId === talk.sessionId);
  return lines.flatMap((line) => {
    const { sessionUpdate, content, _meta } = updateOf(line) ?? {};
    if (!sessionUpdate?.startsWith("user_message")) return [];
    const said = [content].flat().map((block) => block?.text ?? "").join("");
    return [_meta?.["app.circus/taskAgain"], said.startsWith('<circus from="Task">') && said].filter(Boolean);
  });
}

const numbers = (part) => Array.from({ length: 1200 }, (_, line) => (part * 7919 * (line + 1)) % 100003).join(" ");
