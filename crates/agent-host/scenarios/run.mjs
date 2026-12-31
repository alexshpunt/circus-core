// Runs the scenarios with one agent: node crates/agent-host/scenarios/run.mjs codex [helpers|memory|tasks|clowns|codemode] ["short answer" …]
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { agents } from "./agents.mjs";
import { clownScenarios } from "./clowns.mjs";
import { addSlowLanguage, codemodeScenarios, installCodemode } from "./codemode.mjs";
import { CoreHost } from "./core-host.mjs";
import { helperScenarios } from "./helpers.mjs";
import { Host } from "./host.mjs";
import { memoryScenarios } from "./memory.mjs";
import { scenarios as chatScenarios } from "./scenarios.mjs";
import { Talk } from "./talk.mjs";
import { taskScenarios } from "./tasks.mjs";
import { terminalScenarios } from "./terminal.mjs";

const [name, ...wanted] = process.argv.slice(2);
const agent = agents[name];
if (!agent) throw new Error(`Choose an agent: ${Object.keys(agents).join(", ")}`);
const special = { helpers: helperScenarios, memory: memoryScenarios, tasks: taskScenarios, clowns: clownScenarios, codemode: codemodeScenarios };
const set = special[wanted[0]] && wanted.shift();
const withCore = ["helpers", "memory", "tasks", "clowns"].includes(set);
const withCodemode = set === "codemode";
const scenarios = special[set] ?? { ...chatScenarios, ...terminalScenarios };
const names = wanted.length ? wanted : Object.keys(scenarios);
const unknown = names.filter((each) => !scenarios[each]);
if (unknown.length) throw new Error(`There is no scenario: ${unknown.join(", ")}`);

const results = fileURLToPath(new URL(`../../../.local/scenarios/${name}/`, import.meta.url));
await rm(results, { recursive: true, force: true });
await mkdir(results, { recursive: true });
const folder = await mkdtemp(join(tmpdir(), `circus-${name}-`));
for (const [file, content] of Object.entries(agent.files ?? {})) await writeFile(join(folder, file), content);

const host = withCore ? new CoreHost() : new Host();
// Another folder than the one of Herdr Core, which has a host of its own. Short, because the path of a socket has a limit.
const state = await mkdtemp(join(tmpdir(), "agent-host-"));
if (withCodemode) {
  await addSlowLanguage(folder);
  await installCodemode(join(state, "agents"));
}
await host.start(state, {
  PI_CODING_AGENT_SESSION_DIR: join(results, "pi-sessions"),
  ...(withCodemode && { HC_NO_PROGRAMS: "1" }),
});
if (withCodemode) await host.changeSettings({ codemode_agents: [agent.id] });
const talk = new Talk(host, agent, folder);
talk.sessions = join(host.state ?? state, "agents", "sessions");
talk.programs = join(state, "agents", "programs", "bin");
talk.answerQuestions();

const parts = [];
const record = async (title, work) => {
  const from = host.last + 1;
  const started = Date.now();
  const part = { title, from };
  try {
    await work();
  } catch (error) {
    part.failed = error.message;
  }
  part.to = host.last;
  part.seconds = (Date.now() - started) / 1000;
  parts.push(part);
  console.log(`${part.failed ? "FAILED" : "ok"}  ${title}  ${part.seconds.toFixed(1)} s  ${part.failed ?? ""}`);
  return !part.failed;
};

if (await record("new session", () => talk.open())) {
  for (const title of names) await record(title, () => scenarios[title](talk));
  // Its agent outlives the host otherwise.
  await record("end of the session", () => talk.call("session/close", { sessionId: talk.sessionId }));
}
await writeFile(join(results, "parts.json"), JSON.stringify({ sessionId: talk.sessionId, folder, parts }, null, 2));
await writeFile(join(results, "lines.jsonl"), host.lines.map((line) => JSON.stringify(line)).join("\n"));
const problems = host.lines.filter((line) => line.problems);
console.log(`${host.lines.length} lines, ${problems.length} with problems`);
await host.close();
await rm(folder, { recursive: true, force: true });
await rm(state, { recursive: true, force: true });
process.exit(0);
