// Checks a built core before its release, as README.md describes: node check.mjs <herdr-core>
import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { checkData } from "./data.mjs";
import { Stand, kill, until } from "./stand.mjs";
import { Window } from "./window.mjs";

const candidate = resolve(process.argv[2]);
const stand = new Stand();
let window;

async function step(name, run) {
  const start = Date.now();
  await run();
  console.log(`ok  ${name} (${Date.now() - start} ms)`);
}

async function check() {
  let terminal;
  let chats;
  let pi;
  const programs = () => [stand.programIn(terminal).pid, ...agents()];
  const agents = () => chats.map((chat) => stand.agentPid(chat));

  await step("the last release installs and starts", async () => {
    stand.installRelease();
    terminal = await startTerminal();
    window = await Window.open(stand);
  });

  await step("each agent works in a chat", async () => {
    chats = await startWork();
    pi = chats.find(({ agent }) => agent === "pi");
  });

  await step("the update to the candidate stops no terminal and no agent", async () => {
    const before = programs();
    update();
    await reopen(chats);
    assert.deepEqual(programs(), before);
    await answers(terminal, "after the update");
    await endWork(chats);
  });

  await step("a chat takes a message from outside", () => tell(pi, "Hello from a script"));

  await step("an agent starts a helper, hears of its end and reads its answer", () => helper(pi));

  await step("a window reads files", readFiles);

  await step("a crash of the host stops no agent", async () => {
    const before = agents();
    const former = stand.hostPid();
    kill(former);
    await until("new host", () => ![undefined, former].includes(stand.hostPid()));
    await reopen(chats);
    assert.deepEqual(agents(), before);
    await tell(pi, "Hello after the crash of the host");
  });

  await step("a crash of the core stops no terminal and no agent", async () => {
    const before = programs();
    await stand.crashCore();
    await reopen(chats);
    assert.deepEqual(programs(), before);
    await answers(terminal, "after the crash");
    await tell(pi, "Hello after the crash of the core");
  });

  await step("a chat goes on after a power cut", async () => {
    window.close();
    stand.loseEverything();
    window = await Window.open(stand);
    assert.match(await window.conversation(pi), /Hello from a script/);
    await window.resume(pi);
    await tell(pi, "Hello after the power cut");
  });
}

/** A program that repeats each line. */
async function startTerminal() {
  const loop = 'while read -r line; do echo "got $line"; done';
  const { address } = stand.ask("run", "--bg", "--", "sh", "-c", loop);
  await answers(address, "at the start");
  return address;
}

async function answers(terminal, text) {
  stand.hc("send", terminal, text);
  await until(`answer of the terminal ${text}`, () => stand.hc("read", terminal).includes(`got ${text}`));
}

/** Starts a turn of each agent that goes on until the file `go-on` appears in its folder. */
async function startWork() {
  const prompts = {
    pi: "run: until [ -e go-on ]; do sleep 0.1; done; echo Done",
    codex: "alone",
    claude: "alone",
    opencode: "away",
  };
  const chats = [];
  for (const [agent, text] of Object.entries(prompts)) {
    let chat;
    const terminal = await stand.terminalOf(async () => (chat = await window.start(agent, stand.folder(`work/${agent}`))));
    await window.prompt(chat, text);
    chats.push({ ...chat, terminal });
  }
  return chats;
}

async function endWork(chats) {
  for (const chat of chats) {
    writeFileSync(join(chat.folder, "go-on"), "");
    // OpenCode then asks for a permission. The others end their turn.
    const end = chat.agent === "opencode" ? /two / : /Done/;
    await until(`end of the work of ${chat.agent}`, async () => end.test(await window.conversation(chat)));
  }
}

function update() {
  const [former, next] = [stand.version(), stand.run(candidate, ["--version"]).trim()];
  console.log(`    ${former} -> ${next}`);
  // A branch can be older than the last release.
  const force = buildNumber(next) > buildNumber(former) ? [] : ["--force"];
  const core = stand.corePid();
  stand.hc("update", "--from", candidate, ...force);
  assert.equal(stand.version(), next);
  assert.notEqual(stand.corePid(), core);
  assert.deepEqual(stand.commands(), ["circus"]);
}

const buildNumber = (version) => Number(version.match(/-fork\.(\d+)/)[1]);

/** The core or the host is another one now, so a window connects again and opens its chats. */
async function reopen(chats) {
  window.close();
  window = await Window.open(stand);
  for (const chat of chats) await window.resume(chat);
}

/** Types into the terminal of the chat, as `circus send` of another agent does. */
async function tell(chat, text) {
  stand.hc("send", chat.terminal, text);
  await hears(chat, `Read: ${text}`);
}

async function hears(chat, text) {
  const look = async () => (await window.conversation(chat)).includes(text);
  await until(`"${text}" in the chat`, look).catch(async (error) => {
    throw new Error(`${error.message}. It ends with:\n${(await window.conversation(chat)).slice(-1000)}`);
  });
}

async function helper(owner) {
  const start = "run: circus agents start --agent pi 'Look around'";
  const terminal = await stand.terminalOf(() => window.prompt(owner, start));
  const mine = ({ owner: its }) => its?.session === owner.session;
  const { session } = await until("helper", async () => (await window.get("/helpers")).find(mine));

  const answer = `Read: <circus from="${owner.terminal}">Look around</circus>`;
  await hears({ agent: "pi", session }, answer);
  await hears(owner, `Read: <circus>${terminal} finished its turn. Its answer:\n${answer}`);
  await window.prompt(owner, `run: circus agents last ${terminal}`);
  // An agent gets JSON.
  await hears(owner, JSON.stringify(answer));
}

async function readFiles() {
  const folder = stand.folder("notes");
  mkdirSync(join(folder, "deep"));
  writeFileSync(join(folder, "deep/plan.md"), "The plan");
  assert.equal((await window.get("/files?path=~/notes")).entries[0].name, "deep");
  assert.deepEqual((await window.get("/files/names?path=~/notes")).names, ["deep/plan.md"]);
  assert.equal(await window.text("GET", "/files/content?path=~/notes/deep/plan.md"), "The plan");
}

try {
  await check();
  await checkData(candidate);
  console.log("The candidate passed");
} catch (error) {
  console.error(error, `\n${stand.logs()}`);
  process.exitCode = 1;
} finally {
  window?.close();
  stand.remove();
}
