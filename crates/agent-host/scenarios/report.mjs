// Shows what each agent sent in a scenario: node crates/agent-host/scenarios/report.mjs "short answer" [codex …]
// It leaves out usage, status lines and cursors. --all shows them too.
// Without a scenario it shows a table: which kinds of messages came from which agent.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { agents } from "./agents.mjs";

const all = process.argv.includes("--all");
const [title, ...wanted] = process.argv.slice(2).filter((word) => word !== "--all");
const names = wanted.length ? wanted : Object.keys(agents);

const QUIET = /usage|quota|auth\/|cursor_update|app.circus\/(status|widget)|available_commands/;

const read = (agent, file) =>
  readFileSync(fileURLToPath(new URL(`../../../.local/scenarios/${agent}/${file}`, import.meta.url)), "utf8");

const load = (agent) => {
  const lines = read(agent, "lines.jsonl").split("\n").filter(Boolean).map((line) => JSON.parse(line));
  return { lines: lines.filter((line) => line.message), parts: JSON.parse(read(agent, "parts.json")).parts };
};

const short = (value, size = 200) => {
  const line = typeof value === "string" ? value : JSON.stringify(value);
  return line === undefined ? "" : line.length > size ? `${line.slice(0, size)}…` : line;
};

/** The kind of a message: its method or, for an update, the kind of the update. */
function kinds(lines) {
  const methods = new Map(lines.filter(({ message }) => message.method && message.id != null).map(({ message }) => [message.id, message.method]));
  return lines.map((line) => {
    const { method, id, params, error } = line.message;
    const arrow = line.direction === "to_agent" ? "→" : "←";
    if (method === "session/update") return { arrow, kind: params.update.sessionUpdate, session: params.sessionId, body: withoutKind(params.update) };
    if (method) return { arrow, kind: method, body: params };
    return { arrow, kind: `${methods.get(id)} ${error ? "error" : "answer"}`, body: error ?? line.message.result };
  });
}

const withoutKind = ({ sessionUpdate, ...rest }) => rest;

const withoutSession = ({ sessionId, _meta, ...rest } = {}) => (_meta?.quota ? rest : { ...rest, _meta });

function showScenario(agent) {
  const { lines, parts } = load(agent);
  const part = parts.find((each) => each.title === title);
  if (!part) throw new Error(`There is no scenario ${title}: ${parts.map((each) => each.title).join(", ")}`);
  console.log(`\n### ${agent}: ${title}${part.failed ? ` (${part.failed})` : ""}`);
  let last;
  for (const each of kinds(lines).filter((_, index) => lines[index].seq >= part.from && lines[index].seq <= part.to)) {
    if (!all && QUIET.test(each.kind)) continue;
    const chunk = each.kind.endsWith("_chunk");
    if (chunk && last?.kind === each.kind) {
      last.times += 1;
      continue;
    }
    if (last?.times > 1) console.log(`    × ${last.times}`);
    last = { ...each, times: 1 };
    console.log(`${each.arrow} ${each.kind} ${short(withoutSession(each.body ?? undefined))}`);
  }
}

function showKinds() {
  const counts = new Map();
  for (const agent of names) {
    for (const { arrow, kind } of kinds(load(agent).lines)) {
      const row = counts.get(`${arrow} ${kind}`) ?? {};
      row[agent] = (row[agent] ?? 0) + 1;
      counts.set(`${arrow} ${kind}`, row);
    }
  }
  console.table(Object.fromEntries([...counts].sort(([a], [b]) => a.localeCompare(b))), names);
}

if (title) names.forEach(showScenario);
else showKinds();
