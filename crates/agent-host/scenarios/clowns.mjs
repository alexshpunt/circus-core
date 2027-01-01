// What a clown knows of itself after a change, and what a clown in a project knows of the project.
import { mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { equal, includes } from "./checks.mjs";
import { inProject } from "./memory.mjs";
import { Talk, updateOf } from "./talk.mjs";
import { terminalOf } from "./terminal.mjs";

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
      const question = "Which command of circus gives you an icon of your own? Reply only with the command. Do not use tools.";
      includes(await answer(chat, question), "circus clowns icon");
      return chat;
    }),

  "clowns: a clown in a project knows itself, the project and its memory": async (talk) => {
    const shop = await mkdtemp(join(talk.folder, "shop-"));
    await writeFile(join(shop, "AGENTS.md"), "The secret word of this project is marigold.\n");
    await writeFile(join(shop, "CLAUDE.md"), "@AGENTS.md\n");
    await inProject(talk, "bakery");
    const draft = { catalog: "shop", about: "How the shop works", name: "Van", summary: "The van is in bay 4711", kind: "fact" };
    await talk.host.json("POST", "/memory/add", { terminal: await terminalOf(talk), ...draft });
    const place = { task: "Count the tulips", project: "bakery", works_in: shop };
    await withClown(talk, async (clown, change) => {
      const chat = await opened(talk, clown, { [CLOWN]: clown.id });
      await change({ session: chat.sessionId });
      const told = await answer(chat, "What is your name, what is your task, and what is the secret word of the project? Do not use tools.");
      for (const word of ["tilda", "tulips", "marigold"]) includes(told.toLowerCase(), word);
      const before = chat.host.last;
      await chat.turn("From now on you also count the roses. Add it to your task in the AGENTS.md of your home.");
      includes((await readFile(join(clown.folder, "AGENTS.md"), "utf8")).toLowerCase(), "rose");
      const asks = chat.host.lines.filter((line) => line.seq > before && line.message?.method === "session/request_permission");
      if (!talk.profile.asksAlways) equal(asks.length, 0);
      // The list has no row for this chat, so only its clown tells the project.
      const { records } = await talk.host.hcAs(await terminalOf(chat), "memory", "search", "van");
      includes(records[0].summary, "4711");
      equal((await readdir(shop)).sort().join(), "AGENTS.md,CLAUDE.md");
      return chat;
    }, place);
  },
};

/** `work` gives back its chat. The clown and its home go away. */
async function withClown(talk, work, place = {}) {
  let clown = await talk.host.json("POST", "/clowns", { name: "Tilda", agent: talk.agent, ...place });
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
  const cwd = clown.works_in ?? clown.folder;
  const chat = new Talk(talk.host, talk.profile, cwd);
  chat.sessions = talk.sessions;
  const { result, error } = await chat.call("session/new", { cwd, mcpServers: [], _meta: meta });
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
  chat.host.lines.some((line) => line.seq > after && updateOf(line)?.sessionUpdate?.startsWith("user_message") && JSON.stringify(updateOf(line)).includes("<circus"));
