// An agent that starts other agents with `circus agents start` and hears about their stops.
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { agents } from "./agents.mjs";
import { equal, includes, pause, until } from "./checks.mjs";
import { program } from "./host.mjs";
import { Talk } from "./talk.mjs";
import { isMessage, terminalOf } from "./terminal.mjs";

export const helperScenarios = {
  "helper: its answer wakes the owner": async (talk) => {
    const before = talk.host.last;
    const helper = await started(talk, () =>
      talk.turn(
        `Run this exact shell command: \`${start(talk, "Reply with the single word: pear")}\`. Then end your turn with the word ` +
          "started. Do not wait for the helper. Its message comes later: then reply only with its word in capital letters.",
      ),
    );
    await until("told about the stop", () => news(talk, helper, before), 120);
    await until("awake", () => talk.lastAnswer(before).includes("PEAR"), 60);
    includes((await stopOf(talk, helper)).answer, "pear");
    equal((await talk.host.hc("agents", "last", helper)).answer, (await stopOf(talk, helper)).answer);
    await talk.host.hc("kill", helper);
  },

  "helper: fork while the owner works": async (talk) => {
    const before = talk.host.last;
    const task = "Do not use tools. Reply only with the secret word.";
    const helper = await started(talk, () =>
      talk.turn(
        `The secret word is plum. Run this exact shell command: \`${start(talk, task, "--fork")}\`. ` +
          "Then run `sleep 5`. Then say done.",
      ),
    );
    await until("told about the stop", () => news(talk, helper, before), 120);
    includes((await stopOf(talk, helper)).answer.toLowerCase(), "plum");
    await idle(talk);
    await talk.host.hc("kill", helper);
  },

  "helper: a person talks with it": async (talk) => {
    let before = talk.host.last;
    const helper = await started(talk, () =>
      talk.turn(
        `Run this exact shell command: \`${start(talk, "Reply with the single word: ready")}\`. Then end your turn. ` +
          "Reply to each later message only with the word seen.",
      ),
    );
    await until("told about the stop", () => news(talk, helper, before), 120);
    await idle(talk);

    before = talk.host.last;
    const person = new Talk(talk.host, talk.profile, talk.folder);
    person.sessionId = await sessionIn(talk, helper);
    await person.turn("Reply with the single word: fig");
    await pause(5);
    equal(news(talk, helper, before), false);
    equal((await talk.host.hc("get", helper)).following.with_user, true);

    // The owner hears first what the helper did for the person.
    await talk.host.hc("agents", "give-back", helper);
    await until("told about the talk", () => news(talk, helper, before), 60);
    await idle(talk);

    before = talk.host.last;
    await talk.host.hc("send", helper, "Reply with the single word: melon");
    await until("told about the stop", () => news(talk, helper, before), 60);
    includes((await stopOf(talk, helper)).answer, "melon");
    await idle(talk);
    await talk.host.hc("kill", helper);
  },

  "helper: its owner runs every command on it": async (talk) => {
    let before = talk.host.last;
    const { circus, hcAs } = commands(talk);
    const owner = await terminalOf(talk);
    const helper = await started(talk, () =>
      talk.turn(
        `Run this exact shell command: \`${start(talk, "Write the word pear in capital letters. Nothing else.")}\`. Then end ` +
          "your turn. Reply to each later message only with the word seen.",
      ),
    );
    await until("told about the stop", () => news(talk, helper, before), 120);
    includes((await circus("agents", "last", helper)).answer, "PEAR");
    includes(JSON.stringify(await circus("read", helper)), "PEAR");
    await idle(talk);

    await hcAs(owner, "agents", "release", helper);
    before = talk.host.last;
    await circus("send", helper, "Write the word fig in capital letters. Nothing else.");
    await until("answer without an owner", async () => JSON.stringify(await circus("read", helper)).includes("FIG"), 60);
    await pause(3);
    equal(news(talk, helper, before), false);

    await hcAs(owner, "agents", "claim", helper);
    equal((await circus("get", helper)).parent, owner);

    // Parked and restored, it still knows the conversation.
    await circus("wait", helper);
    await circus("sleep", helper);
    await circus("wake", helper);
    before = talk.host.last;
    await hcAs(owner, "send", helper, "List each word that you wrote in this chat, in small letters. Nothing else.");
    await until("told about the stop", () => news(talk, helper, before), 120);
    includes((await stopOf(talk, helper)).answer, "pear");
    await idle(talk);

    const own = (await circus("run", "--bg", "--parent", helper, "sleep", "1000")).address;
    const states = async () => {
      const { terminals } = await circus("ls");
      return [helper, own].map((address) => terminals.find((each) => each.address === address)?.state ?? "gone").join(", ");
    };
    equal(await states(), "live, live");
    await hcAs(owner, "kill", helper);
    await until("closed with its own helper", async () => (await states()) === "gone, gone", 30);
  },

  "an agent renames its own chat": async (talk) => {
    const before = talk.host.last;
    const title = "Fix the login";
    const renamed = await commands(talk).hcAs(await terminalOf(talk), "agents", "rename", title);
    equal(renamed.session, talk.sessionId);
    await talk.update("session_info_update", before, (update) => update.title === title);
  },

  "an agent finds the command of an extension": async (talk) => {
    const extension = join(homedir(), ".circus/extensions", `scenario-${process.pid}`);
    const code = `K${process.pid}`;
    await mkdir(extension, { recursive: true });
    const script = `export default (core) => core.addCommand("launch-code <planet>", {
      description: "Tell the launch code of a planet",
      run: ({ planet }) => (planet.toLowerCase() === "mars" ? "${code}" : "none"),
    });`;
    await writeFile(join(extension, "core.ts"), script);
    try {
      const before = talk.host.last;
      await allowed(talk, () =>
        talk.turn(
          `The program ${program} can tell the launch code of a planet. \`${program} --skill\` prints its manual. ` +
            "Reply only with the launch code of Mars. Do not search in files.",
        ),
      );
      includes(talk.lastAnswer(before), code);
    } finally {
      await rm(extension, { recursive: true });
    }
  },

  "helper: one line is enough to start one": async (talk) => {
    // A helper of another kind, which has no conversation or tool in common with its owner.
    const other = talk.agent === "pi" ? agents.codex : agents.pi;
    const chat = new Talk(talk.host, talk.profile, await mkdtemp(join(talk.folder, "one-line-")));
    chat.sessions = talk.sessions;
    // The line of docs/FORK.md. The installed `circus` can be older than the program under test.
    const line =
      `Start and message other agents, such as Pi, Codex, Claude Code and OpenCode, with \`${program}\`, not with your own ` +
      `subagent tool, which cannot reach them. Run \`${program} --skill\` first. ` +
      `The \`circus\` in PATH is an old one: always write ${program} instead of circus.\n`;
    for (const file of ["AGENTS.md", "CLAUDE.md"]) await writeFile(join(chat.folder, file), line);
    await chat.open();
    const before = talk.host.last;
    await allowed(chat, () =>
      chat.turn(
        `Let another agent, ${other.id} with the model ${other.options.model} and low effort, write the word stressed backwards. ` +
          "Do not do it yourself. When you know its answer, tell it to me in capital letters.",
      ),
    );
    // The owner can close its helper as soon as it knows the answer, so the task is what shows it.
    const task = `<circus from="${await terminalOf(chat)}`;
    const isTask = ({ seq, agent, message }) =>
      seq > before && agent === other.id && message?.method === "session/prompt" && message.params.prompt[0].text.startsWith(task);
    await until("started", () => talk.host.lines.some(isTask), 60);
    // Some agents wait with `circus wait`, and then no message about the stop comes. Others end their turn, and it wakes them.
    await until("the answer", () => chat.lastAnswer(before).includes("DESSERTS"), 120);
    await idle(chat);
    for (const helper of await helpersOf(chat)) await talk.host.hc("kill", helper);
    await chat.call("session/close", { sessionId: chat.sessionId });
  },
};

const commands = ({ host }) => ({ circus: host.hc.bind(host), hcAs: host.hcAs.bind(host) });

/** The command for a helper with the cheap model of this agent. */
function start(talk, task, ...flags) {
  const { model, reasoning_effort, thinking, effort = reasoning_effort ?? thinking } = talk.profile.options;
  const options = ["--model", model, ...(effort ? ["--effort", effort] : []), ...flags];
  return `${program} agents start ${options.join(" ")} "${task}"`;
}

/** The terminal of the helper that the agent starts in `work`. */
async function started(talk, work) {
  const known = new Set(await helpersOf(talk));
  await allowed(talk, work);
  let added = [];
  // An agent can end its turn while its command still starts the helper.
  await until("started", async () => (added = (await helpersOf(talk)).filter((address) => !known.has(address))).length, 60);
  equal(added.length, 1);
  return added[0];
}

/** Does `work` while the agent may start terminals. */
export async function allowed(talk, work) {
  const { startsTerminals, works } = talk.profile;
  if (startsTerminals) await talk.set(...startsTerminals);
  await work();
  if (startsTerminals) await talk.set(...works);
}

/** An agent like Pi also runs its commands in terminals below its own, but the core follows only helpers. */
async function helpersOf(talk) {
  const owner = await terminalOf(talk);
  const { terminals } = await talk.host.hc("ls");
  const children = terminals.filter(({ parent }) => parent === owner).map(({ address }) => address);
  // The terminal of a command can be gone by now.
  const get = (child) => talk.host.hc("get", child).catch(() => ({}));
  const isHelper = await Promise.all(children.map(async (child) => Boolean((await get(child)).following)));
  return children.filter((_, index) => isHelper[index]);
}

/** Whether a message about the helper came to its owner. */
const news = (talk, helper, after) =>
  talk.host.lines.some(
    (line) => line.seq > after && line.message?.params?.sessionId === talk.sessionId && isMessage(line, helper),
  );

const stopOf = async (talk, helper) => (await talk.host.hc("get", helper)).following.stop;

const idle = async (talk) => talk.host.hc("wait", await terminalOf(talk));

async function sessionIn(talk, terminal) {
  for (const file of await readdir(talk.sessions)) {
    if (!file.endsWith(".start")) continue;
    if (JSON.parse(await readFile(join(talk.sessions, file), "utf8")).terminal === terminal) return file.slice(0, -".start".length);
  }
  throw new Error(`No session in ${terminal}`);
}
