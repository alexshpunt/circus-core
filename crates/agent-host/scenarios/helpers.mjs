// An agent that starts other agents with `hc agents start` and hears about their stops.
import { readdir, readFile } from "node:fs/promises";
import { join } from "node:path";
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
};

/** The command for a helper with the cheap model of this agent. */
function start(talk, task, ...flags) {
  const { model, reasoning_effort, thinking, effort = reasoning_effort ?? thinking } = talk.profile.options;
  const options = ["--model", model, ...(effort ? ["--effort", effort] : []), ...flags];
  return `${program} agents start ${options.join(" ")} "${task}"`;
}

/** The terminal of the helper that the agent starts in `work`. */
async function started(talk, work) {
  const { startsTerminals, works } = talk.profile;
  const known = new Set(await helpersOf(talk));
  if (startsTerminals) await talk.set(...startsTerminals);
  await work();
  if (startsTerminals) await talk.set(...works);
  let added = [];
  // An agent can end its turn while its command still starts the helper.
  await until("started", async () => (added = (await helpersOf(talk)).filter((address) => !known.has(address))).length, 60);
  equal(added.length, 1);
  return added[0];
}

async function helpersOf(talk) {
  const owner = await terminalOf(talk);
  const { terminals } = await talk.host.hc("ls");
  return terminals.filter(({ parent }) => parent === owner).map(({ address }) => address);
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
