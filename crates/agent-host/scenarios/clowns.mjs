// What a clown knows of itself after a change: its name and the common text of all clowns.
import { readFile, rm } from "node:fs/promises";
import { join } from "node:path";
import { equal, includes } from "./checks.mjs";
import { Talk, updateOf } from "./talk.mjs";

const CLOWN = "app.circus/clown";
const NAME = "What is your name? One word. Do not use tools.";

export const clownScenarios = {
  "clowns: a clown learns its new name with the next message": (talk) =>
    withClown(talk, async (clown, change) => {
      const chat = await opened(talk, clown, { [CLOWN]: clown.id });
      await change({ session: chat.sessionId });
      includes(await answer(chat, NAME), "Tilda");
      const before = talk.host.last;
      await change({ name: "Bruno" });
      includes(await answer(chat, NAME), "Bruno");
      includes(await answer(chat, NAME), "Bruno");
      equal(isShown(chat, before), false);
      includes(await readFile(join(clown.folder, "AGENTS.md"), "utf8"), "Your name is Tilda.");
      return chat;
    }),

  "clowns: the common text reaches a conversation that began without it": (talk) =>
    withClown(talk, async (clown, change) => {
      const chat = await opened(talk, clown);
      await answer(chat, "Reply only: ok");
      await change({ session: chat.sessionId });
      const question = "Which command of hc gives you an icon of your own? Reply only with the command. Do not use tools.";
      includes(await answer(chat, question), "hc clowns icon");
      return chat;
    }),
};

/** `work` gives back its chat. The clown and its home go away. */
async function withClown(talk, work) {
  let clown = await talk.host.json("POST", "/clowns", { name: "Tilda", agent: talk.agent });
  const change = async (changes) => {
    clown = await talk.host.json("PATCH", `/clowns/${clown.id}`, { version: clown.version, changes });
  };
  try {
    const chat = await work(clown, change);
    await chat.call("session/close", { sessionId: chat.sessionId });
  } finally {
    await rm(clown.folder, { recursive: true, force: true });
  }
}

async function opened(talk, clown, meta) {
  const chat = new Talk(talk.host, talk.profile, clown.folder);
  const { result, error } = await chat.call("session/new", { cwd: clown.folder, mcpServers: [], _meta: meta });
  if (error) throw new Error(`session/new: ${JSON.stringify(error)}`);
  chat.sessionId = result.sessionId;
  for (const [configId, value] of Object.entries(chat.profile.options)) await chat.set(configId, value);
  return chat;
}

async function answer(chat, question) {
  const before = chat.host.last;
  await chat.turn(question);
  return chat.lastAnswer(before);
}

/** Whether a window shows the text of Circus as words of the user. */
const isShown = (chat, after) =>
  chat.host.lines.some((line) => line.seq > after && updateOf(line)?.sessionUpdate?.startsWith("user_message") && JSON.stringify(updateOf(line)).includes("<hc"));
