// Stands in for `hc linear`. `linear.json` beside it has what Linear knows and how it fails, and `linear.log` gets the requests.
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const file = join(import.meta.dirname, "linear.json");
const linear = JSON.parse(readFileSync(file, "utf8"));
const { query, variables } = JSON.parse(readFileSync(process.argv[process.argv.indexOf("--input-file") + 1], "utf8"));
appendFileSync(join(import.meta.dirname, "linear.log"), JSON.stringify({ query, variables }) + "\n");

const isChange = query.startsWith("mutation");
const failure = isChange && linear.failure;
if (failure === "lost") change();
const answer = failure
  ? { ok: false, errors: failure === "lost" ? [] : [{ message: failure }], error: "LINEAR_GRAPHQL_FAILED" }
  : { ok: true, workspace: "shop", data: data() };
console.log(JSON.stringify({ graphql: answer }));

function data() {
  if (isChange) return { changed: { issue: { url: change() } } };
  if (query.includes("team(id")) {
    const states = ["backlog", "unstarted", "started", "completed", "canceled"];
    return { team: { states: { nodes: states.map((type, position) => ({ id: type, name: type, type, position })) } } };
  }
  if (query.includes("projects(")) {
    const wanted = variables.filter.name.eqIgnoreCase;
    const nodes = wanted === "Till" ? [{ id: "till", name: "Till", url: "https://linear.app/shop/project/till-1", teams: { nodes: [{ id: "team" }] } }] : [];
    return { projects: { nodes } };
  }
  if (query.includes("issue(id")) return { issue: linear.issues.find(({ id }) => id === variables.id) };
  if (variables.id) return { issues: { nodes: linear.issues.filter(({ id }) => id === variables.id) } };
  const { project, createdAt } = variables.filter;
  const found = linear.issues.filter((issue) =>
    project ? issue.project?.id === project.id.eq : issue.createdAt > createdAt.gt && issue.description.includes("GitHub intake: "),
  );
  const from = Number(variables.after ?? 0);
  // Two pages, so that the host has to ask for the second one.
  const nodes = found.slice(from, from + 2);
  return { issues: { nodes, pageInfo: { hasNextPage: from + 2 < found.length, endCursor: String(from + 2) } } };
}

function change() {
  const id = variables.id ?? variables.fields.id;
  if (!variables.id) linear.issues.push({ id });
  writeFileSync(file, JSON.stringify(linear));
  return `https://linear.app/shop/issue/${id}`;
}
