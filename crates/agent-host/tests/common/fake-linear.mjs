// Stands in for `circus linear`. `linear.json` beside it has what Linear knows and how it fails, and `linear.log` gets the requests.
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const file = join(import.meta.dirname, "linear.json");
const linear = JSON.parse(readFileSync(file, "utf8"));
const { query, variables } = JSON.parse(readFileSync(process.argv[process.argv.indexOf("--input-file") + 1], "utf8"));
appendFileSync(join(import.meta.dirname, "linear.log"), JSON.stringify({ query, variables }) + "\n");

const isChange = query.startsWith("mutation");
const failure = isChange && linear.failure;
if (failure === "lost") query.includes("issue") ? change() : changeMilestone();
const answer = failure
  ? { ok: false, errors: failure === "lost" ? [] : [{ message: failure }], error: "LINEAR_GRAPHQL_FAILED" }
  : { ok: true, workspace: "shop", data: data() };
console.log(JSON.stringify({ graphql: answer }));

function data() {
  if (query.includes("projectMilestones(")) return { project: { projectMilestones: { nodes: linear.milestones ?? [] } } };
  if (isChange) return { changed: query.includes("projectMilestone") && !query.includes("issue") ? { projectMilestone: changeMilestone() } : { issue: change() } };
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
  const { id = variables.id, stateId, parentId, projectMilestoneId, ...fields } = variables.fields;
  if (!variables.id) linear.issues.push({ id, url: `https://linear.app/shop/issue/${id}` });
  const issue = linear.issues.find((one) => one.id === id);
  Object.assign(issue, fields, stateId && { state: { id: stateId, name: stateId, type: stateId } });
  if (parentId !== undefined) issue.parent = parentId && { id: parentId };
  if (projectMilestoneId !== undefined) issue.projectMilestone = projectMilestoneId && { id: projectMilestoneId };
  writeFileSync(file, JSON.stringify(linear));
  return issue;
}

function changeMilestone() {
  const { id = variables.id, projectId, ...fields } = variables.fields;
  linear.milestones ??= [];
  if (!variables.id) linear.milestones.push({ id, sortOrder: linear.milestones.length });
  const milestone = linear.milestones.find((one) => one.id === id);
  Object.assign(milestone, fields);
  writeFileSync(file, JSON.stringify(linear));
  return milestone;
}
