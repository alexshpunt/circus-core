// Tasks: what the agents have to do, and the steps of the work of one agent. The agent host keeps them and has all rules,
// such as one task for a chat. Here are only the commands and their texts.

import { readFile } from "node:fs/promises";
import { resolve } from "node:path";

type Context = { terminal: string | null; folder: string };
type Option = { value?: string; multiple?: boolean; description: string };
type Command<Args> = {
  description: string;
  options: Record<string, Option>;
  run(args: Args, context: Context): Promise<{ text: string; json: object }>;
};
type Core = {
  addCommand<Args>(usage: string, command: Command<Args>): void;
  host<Result>(method: string, path: string, body?: object): Promise<Result>;
  ownAgent(context: Context): Promise<string | null>;
};
type Step = { number: number; text: string; state: "next" | "now" | "done" };
type Linked = { number: string; title: string; status: string };
type Brief = {
  number: string;
  title: string;
  status: string;
  priority: string;
  reason?: string;
  /** The one that the task counts for. `milestone_from` is the task above that has it. */
  milestone?: string;
  milestone_from?: string;
  parent?: Linked;
  parts?: [number, number];
  labels?: string[];
  project: string | null;
  chat: { name: string } | null;
  linear?: { url: string | null; copied: string | null; fault: string | null };
  steps: [number, number];
  waits_for?: string[];
  quote?: string;
};
type Text = "description" | "state" | "findings" | "deviations" | "verification";
type Full = Brief &
  Record<Text, string> & {
    is_yours: boolean;
    version: number;
    todo: Step[];
    children: Linked[];
    blocks: Linked[];
    blocked_by: Linked[];
    related: Linked[];
    log: { time: string; by: string; text: string }[];
  };
type Changes = { changes: { field: string; from: string | null; to: string | null }[] };
type EditedAll = { changed: (Brief & Changes)[]; same: string[] };
type Milestone = {
  version: number;
  name: string;
  description: string;
  state: "open" | "finished";
  date: string | null;
  project: string | null;
  tasks: [number, number];
  working: number;
};
type MilestoneFields = { description?: string; date?: string; after?: string; first?: boolean; project?: string };
type Own = { task: Full | null; is_helper: boolean; todo: Step[]; former: Brief | null };
type Found = { tasks: Brief[]; count: number; kept_here: boolean; notes: string[] };
type Restored = { texts: number; lines: number; periods: number; copies: number; different: [string, string][]; missing: string[] };
type Imported = { project: string; linear: string; added: number; known: number; milestones: number; parents: number; renumbered: [string, string][] };
type CopyState = {
  project: string;
  linear: string | null;
  copies: boolean;
  rounds: { minutes: number; ended: string | null; fault: string | null };
  waits: number;
  refused: string[];
  sends?: { new: string[]; changed: string[] };
};
type Fields = Partial<Record<Text | "title" | "status" | "priority" | "reason" | "milestone" | "parent" | "project", string>> &
  Partial<Record<"label" | "unlabel" | "blocks" | "blocked-by" | "related" | "unlink", string[]>> & {
    version?: string;
    append?: boolean;
  };
type Filters = {
  status?: string[];
  label?: string[];
  milestone?: string;
  parent?: string;
  project?: string;
  all?: boolean;
  limit?: string;
};

const TEXTS: Text[] = ["description", "state", "findings", "deviations", "verification"];
const STATUSES = ["backlog", "next", "working", "done", "canceled"];
const PRIORITIES = ["urgent", "high", "medium", "low"];
const MARKS = { next: "[ ]", now: "[>]", done: "[x]" };
/** An agent needs the last ones. All are in the JSON of --log. */
const LOG_ENTRIES = 5;
/** A file can have more than one request takes. */
const RESTORED_AT_ONCE = 10;

const FIELDS: Record<string, Option> = {
  priority: { value: "PRIORITY", description: "urgent, high, medium or low" },
  reason: { value: "TEXT", description: "Why it has this priority" },
  milestone: { value: "NAME", description: "The larger goal that it belongs to, by its name in `circus tasks milestone ls`, or none. Without one, the milestone of its parent counts" },
  parent: { value: "NUMBER", description: "The larger task that it is a part of, or none" },
  label: { value: "LABEL", multiple: true, description: "Its kind or area" },
  project: { value: "NAME", description: "Its project, or none (default: the project of your chat)" },
  blocks: { value: "NUMBER", multiple: true, description: "A task that waits for this one" },
  "blocked-by": { value: "NUMBER", multiple: true, description: "A task that must end first" },
  related: { value: "NUMBER", multiple: true, description: "Another task that belongs to it" },
  description: { value: "TEXT", description: "The problem, the wanted result and the decisions" },
};
const MILESTONE_FIELDS: Record<string, Option> = {
  description: { value: "TEXT", description: "What is there when it is finished, and why" },
  date: { value: "DATE", description: "The day when it must be finished, such as 2027-02-28, or none" },
  after: { value: "NAME", description: "Put it behind this milestone" },
  first: { description: "Put it before all others" },
};
const IN_PROJECT: Record<string, Option> = {
  project: { value: "NAME", description: "Its project (default: the outermost project around your chat)" },
};
const FILTERS: Record<string, Option> = {
  status: { value: "STATUS", multiple: true, description: `One of: ${STATUSES.join(", ")}` },
  label: { value: "LABEL", multiple: true, description: "Only tasks with this label" },
  milestone: { value: "NAME", description: "Only tasks of this milestone, or none for those without one" },
  parent: { value: "NUMBER", description: "Only the parts of this task, or none for those that are no part" },
  project: { value: "NAME", description: "Another project, or none (default: the outermost project around your chat, with all projects in it)" },
  all: { description: "The tasks of all projects" },
  limit: { value: "N", description: "How many to print (default: 50)" },
};

export default function tasks(core: Core) {
  const ask = async <Result>(context: Context, path: string, body: object = {}): Promise<Result> => {
    try {
      return await core.host<Result>("POST", path, { ...body, terminal: await core.ownAgent(context) });
    } catch (error) {
      if ((error as { status?: number }).status === 404) Object.assign(error as Error, { kind: "not_found" });
      throw error;
    }
  };
  const changed = (task: Full, what: string) => ({
    text: `${what} ${line(task)}`,
    // The agent knows the texts, because it wrote them.
    json: { number: task.number, title: task.title, status: task.status, version: task.version },
  });

  core.addCommand<Fields & { title: string; status?: string; take?: boolean }>("tasks new <title>", {
    description: "Make a task",
    options: {
      ...FIELDS,
      status: { value: "STATUS", description: "next or backlog (default: next)" },
      take: { description: "Begin to work on it at once" },
    },
    async run({ take, ...fields }, context) {
      const task = await ask<Full>(context, "/tasks/new", { wanted: toEdit(fields) });
      if (!take) return changed(task, "Made");
      try {
        return changed(await ask<Full>(context, "/tasks/take", { number: task.number }), "Made, and you work on it:");
      } catch (error) {
        // Without the number, the agent makes the task a second time.
        const { message } = error as Error;
        throw Object.assign(error as Error, { message: `Made ${task.number}, but you do not work on it. ${message}` });
      }
    },
  });
  core.addCommand<Filters>("tasks ls", {
    description: "List the open tasks of your project, those in work and the most important ones first",
    options: FILTERS,
    run: async (filters, context) => describeFound(await ask<Found>(context, "/tasks/find", { wanted: toFilter(filters) })),
  });
  core.addCommand<Filters & { words: string[] }>("tasks search <words...>", {
    description: "Find tasks by the words in all their texts, also finished ones",
    options: FILTERS,
    async run({ words, ...filters }, context) {
      return describeFound(await ask<Found>(context, "/tasks/find", { wanted: { ...toFilter(filters), words } }));
    },
  });
  core.addCommand<{ number?: string; log?: boolean }>("tasks show [number]", {
    description:
      "Show a task with its State, steps and all other texts. Without a number: the task that you work on. " +
      "Run it after your context was compacted or your chat started again",
    options: { log: { description: "The whole log, not only its end" } },
    async run({ number, log = false }, context) {
      if (number) {
        const task = await ask<Full>(context, "/tasks/read", { number });
        return { text: describe(task, log), json: withLog(task, log) };
      }
      const own = await ask<Own>(context, "/tasks/own");
      return { text: describeOwn(own, log), json: { ...own, task: own.task && withLog(own.task, log), note: noteOf(own) } };
    },
  });
  core.addCommand<Fields & { numbers: string[] }>("tasks edit <numbers...>", {
    description:
      "Change a task, or give several tasks at once the same milestone, parent, priority, labels, links, status or project. " +
      "A text replaces the old one, and this needs the version from `circus tasks show`",
    options: {
      title: { value: "TEXT", description: "A new title" },
      status: { value: "STATUS", description: "next, backlog or done, which needs a Verification. This also opens a finished task again. To cancel, use `circus tasks cancel`" },
      ...FIELDS,
      unlabel: { value: "LABEL", multiple: true, description: "Take a label away" },
      unlink: { value: "NUMBER", multiple: true, description: "Take all links to this task away" },
      state: { value: "TEXT", description: "Where the work is now, for you after a compaction or for the next agent. Facts only: the steps are in `circus todo`" },
      findings: { value: "TEXT", description: "What you learned that others need" },
      deviations: { value: "TEXT", description: "Where the work differs from the description, and why" },
      verification: { value: "TEXT", description: "How you checked the result" },
      append: { description: "Add the texts to the end of the old ones. This needs no version" },
      version: { value: "VERSION", description: "The version of the texts that you read" },
    },
    async run({ numbers, ...fields }, context) {
      const wanted = toEdit(fields);
      if (numbers.length > 1) return describeEdits(await ask<EditedAll>(context, "/tasks/edit-all", { numbers, wanted }));
      const task = await ask<Full & Changes>(context, "/tasks/edit", { number: numbers[0], wanted });
      const { text, json } = changed(task, "Changed");
      return { text, json: { ...json, changes: task.changes } };
    },
  });
  core.addCommand<{ project?: string; all?: boolean }>("tasks milestone ls", {
    description: "List the open milestones of your project in their order, each with its number of finished tasks",
    options: { ...IN_PROJECT, all: { description: "Also the finished ones" } },
    async run({ project, all = false }, context) {
      const { milestones } = await ask<{ milestones: Milestone[] }>(context, "/tasks/milestones", { project });
      const shown = milestones.filter(({ state }) => all || state === "open");
      const hidden = milestones.length - shown.length;
      const rows = shown.map((milestone) => `- ${milestoneLine(milestone)}`).join("\n");
      const more = hidden > 0 && `${hidden} finished milestones are not here. --all shows them.`;
      return { text: [rows || "There is no open milestone.", more].filter(Boolean).join("\n\n"), json: { milestones: shown, hidden } };
    },
  });
  core.addCommand<{ name: string; project?: string }>("tasks milestone show <name>", {
    description: "Show a milestone with its description and all its tasks",
    options: IN_PROJECT,
    async run(args, context) {
      const { list, ...milestone } = await ask<Milestone & { list: Brief[] }>(context, "/tasks/milestones/read", args);
      const tasks = list.map((task) => `- ${line(task)}`).join("\n");
      const parts = [
        milestoneLine(milestone),
        milestone.description,
        `## Tasks\n${tasks || "It has no tasks. Give it some with `circus tasks edit NUMBERS --milestone NAME`."}`,
        `Version: ${milestone.version}`,
      ];
      return { text: parts.filter(Boolean).join("\n\n"), json: { ...milestone, list } };
    },
  });
  core.addCommand<MilestoneFields & { name: string }>("tasks milestone new <name>", {
    description: "Make a milestone, at the end of the others",
    options: { ...MILESTONE_FIELDS, ...IN_PROJECT },
    async run({ project, ...wanted }, context) {
      return milestoneChanged(await ask<Milestone>(context, "/tasks/milestones/new", { project, wanted }), "Made");
    },
  });
  core.addCommand<MilestoneFields & { name: string; rename?: string; status?: string; version?: string }>("tasks milestone edit <name>", {
    description: "Change a milestone. A new description replaces the old one, and this needs the version from `circus tasks milestone show`",
    options: {
      rename: { value: "NAME", description: "A new name. Its tasks stay in it" },
      status: { value: "STATUS", description: "finished or open" },
      ...MILESTONE_FIELDS,
      ...IN_PROJECT,
      version: { value: "VERSION", description: "The version that you read" },
    },
    async run({ name, project, rename, status, version, ...fields }, context) {
      check("status", status, ["open", "finished"]);
      const wanted = {
        ...fields,
        name: rename,
        finished: status === undefined ? undefined : status === "finished",
        version: version === undefined ? undefined : toCount(version),
      };
      return milestoneChanged(await ask<Milestone>(context, "/tasks/milestones/edit", { name, project, wanted }), "Changed");
    },
  });
  core.addCommand<{ name: string; project?: string }>("tasks milestone rm <name>", {
    description: "Remove a milestone that has no tasks",
    options: IN_PROJECT,
    run: async (args, context) => milestoneChanged(await ask<Milestone>(context, "/tasks/milestones/remove", args), "Removed"),
  });
  core.addCommand<{ number: string; text: string }>("tasks note <number> <text>", {
    description: "Write a line into the log of a task, such as a milestone or a decision",
    options: {},
    run: async (args, context) => changed(await ask<Full>(context, "/tasks/note", args), "Noted in"),
  });
  core.addCommand("tasks leave", {
    description: "Let your task go, unfinished. Its State and steps stay for the next agent",
    options: {},
    run: async (_, context) => changed(await ask<Full>(context, "/tasks/leave"), "You left"),
  });
  core.addCommand<{ numbers: string[]; reason?: string }>("tasks cancel [numbers...]", {
    description: "End tasks without a result, also those that nobody took. Without a number: the task that you work on",
    options: { reason: { value: "TEXT", description: "Why nobody has to do it. It goes into the log, and each cancel needs it" } },
    async run({ numbers, reason }, context) {
      if (!reason?.trim()) throw refusal("Tell why with --reason TEXT");
      if (!numbers.length) return changed(await ask<Full>(context, "/tasks/end", { as: "canceled", reason }), "Canceled");
      const wanted = { status: "canceled", because: reason };
      if (numbers.length > 1) return describeEdits(await ask<EditedAll>(context, "/tasks/edit-all", { numbers, wanted }));
      return changed(await ask<Full>(context, "/tasks/edit", { number: numbers[0], wanted }), "Canceled");
    },
  });
  core.addCommand<{ project: string; into?: string }>("tasks import <project>", {
    description: "Bring all tasks and milestones of a Linear project into a project of Circus. Those that are here already stay as they are, and get their parent if they have none",
    options: { into: { value: "NAME", description: "The project of Circus (default: the project of your chat)" } },
    async run({ project, into }, context) {
      const result = await ask<Imported>(context, "/tasks/import", { linear: project, project: into });
      const { added, known, milestones, parents, renumbered } = result;
      const lines = [
        `Brought ${added} tasks from ${result.linear} into ${result.project}. ${known} were here already.`,
        `${milestones} milestones came too, and ${parents} tasks got their parent.`,
        "Linear did not change. The agents work with the tasks here from now on, and new tasks of the GitHub receiver come by themselves.",
        ...renumbered.map(([before, now]) => `${before} of Circus is ${now} now, because Linear has a task ${before}.`),
      ];
      return { text: lines.join("\n"), json: result };
    },
  });
  core.addCommand<{ file: string }>("tasks restore <file>", {
    description:
      "Give tasks the texts, the log and the periods of work that they had in an earlier tool, from a JSON file. A text that a task has here already stays, and so do its periods. Do it only when the user asks for it",
    options: {},
    async run({ file }, context) {
      const { tasks, copies } = await readEarlier(resolve(context.folder, file));
      const all: Restored = { texts: 0, lines: 0, periods: 0, copies: 0, different: [], missing: [] };
      for (let from = 0; from < tasks.length; from += RESTORED_AT_ONCE) {
        const wanted = { tasks: tasks.slice(from, from + RESTORED_AT_ONCE), copies };
        const part = await ask<Restored>(context, "/tasks/restore", { wanted });
        all.texts += part.texts;
        all.lines += part.lines;
        all.periods += part.periods;
        all.copies += part.copies;
        all.different.push(...part.different);
        all.missing.push(...part.missing);
      }
      const lines = [
        `Added ${all.texts} texts and ${all.lines} lines of the log. Removed ${all.copies} lines that were copies. ${all.periods} tasks got their periods.`,
        ...all.different.map(([number, name]) => `${number} has another ${name} here, and it stays.`),
        ...all.missing.map((number) => `There is no task ${number} here.`),
      ];
      return { text: lines.join("\n"), json: all };
    },
  });
  core.addCommand<{ state?: string; project?: string; to?: string; confirm?: string; every?: string }>("tasks copy [state]", {
    description: "Show the copy of the tasks that Linear gets and its last round, or turn it on or off. Do it only when the user asks for it. `on` first shows what would go to Linear, and `now` does not wait for the next round",
    options: {
      project: { value: "NAME", description: "The project of Circus (default: the project of your chat)" },
      to: { value: "PROJECT", description: "The Linear project, for a project without an import" },
      confirm: { value: "COUNT", description: "Start the copy, after the user saw what it sends and agreed" },
      every: { value: "MINUTES", description: "The pause between two rounds, for all projects (default: 30)" },
    },
    async run({ state, project, to, confirm, every }, context) {
      check("state", state, ["on", "off", "now"]);
      if (to !== undefined && state !== "on") throw refusal("--to needs `circus tasks copy on`");
      if (confirm !== undefined && (state !== "on" || !/^\d+$/.test(confirm)))
        throw refusal("--confirm needs `circus tasks copy on` and the number that it told");
      if (every !== undefined && !/^[1-9]\d{0,4}$/.test(every)) throw refusal("--every needs a number of minutes from 1");
      const result = await ask<CopyState>(context, "/tasks/copy", {
        wanted: {
          copies: state === "on" || state === "off" ? state === "on" : undefined,
          now: state === "now",
          project,
          to,
          confirm: confirm === undefined ? undefined : Number(confirm),
          minutes: every === undefined ? undefined : Number(every),
        },
      });
      if (state === "now" && result.rounds.fault)
        throw Object.assign(new Error(`Linear did not take the round: ${result.rounds.fault}`), {
          kind: "unavailable",
          hint: "nothing is lost, and the next round tries it again",
        });
      return { text: result.sends ? describeSends(result) : describeCopy(result), json: result };
    },
  });

  const todo = async (context: Context, wanted?: object) => {
    const { steps } = await ask<{ steps: Step[] }>(context, "/todo", { wanted: wanted ?? null });
    return { text: describeSteps(steps) || "You have no steps. Add some with `circus todo add TEXT...`.", json: { steps } };
  };
  core.addCommand("todo", {
    description: "Show the steps of your work. They belong to your task, or to your chat while it has none",
    options: {},
    run: (_, context) => todo(context),
  });
  core.addCommand<{ texts: string[]; after?: string }>("todo add <texts...>", {
    description: "Add steps, one for each text. If all steps are done, the new ones replace them",
    options: { after: { value: "STEP", description: "Put them behind this step, or behind 0 (default: at the end)" } },
    run: ({ texts, after }, context) =>
      todo(context, { do: "add", texts, after: after === undefined ? undefined : toCount(after) }),
  });
  core.addCommand<{ step: string }>("todo start <step>", {
    description: "Mark the step that you work on now",
    options: {},
    run: ({ step }, context) => todo(context, { do: "start", step: toCount(step) }),
  });
  core.addCommand<{ steps: string[]; all?: boolean; undo?: boolean }>("todo done [steps...]", {
    description: "Mark steps as done",
    options: { all: { description: "All steps" }, undo: { description: "Take the mark away" } },
    run({ steps, all, undo }, context) {
      if (all ? steps.length || undo : !steps.length) throw refusal("Name the steps by their numbers, or use --all");
      return todo(context, all ? { do: "done_all" } : { do: undo ? "undone" : "done", steps: steps.map(toCount) });
    },
  });
  core.addCommand<{ step: string; text: string }>("todo edit <step> <text>", {
    description: "Change the text of a step",
    options: {},
    run: ({ step, text }, context) => todo(context, { do: "edit", step: toCount(step), text }),
  });
  core.addCommand<{ steps: string[] }>("todo rm <steps...>", {
    description: "Remove steps. The numbers of the later ones change",
    options: {},
    run: ({ steps }, context) => todo(context, { do: "remove", steps: steps.map(toCount) }),
  });
  core.addCommand("todo clear", {
    description: "Remove all finished steps. The log of your task keeps their texts",
    options: {},
    run: (_, context) => todo(context, { do: "clear" }),
  });
}

async function readEarlier(path: string): Promise<{ tasks: object[]; copies?: string[] }> {
  try {
    const earlier = JSON.parse(await readFile(path, "utf8"));
    if (Array.isArray(earlier?.tasks)) return earlier;
  } catch (error) {
    throw refusal(`${path} cannot be read: ${(error as Error).message}`);
  }
  throw refusal(`${path} has no list \`tasks\``);
}

function toEdit({ version, "blocked-by": blocked_by, ...fields }: Fields): object {
  check("status", fields.status, STATUSES);
  check("priority", fields.priority, PRIORITIES);
  return { ...fields, blocked_by, version: version === undefined ? undefined : toCount(version) };
}

function toFilter({ limit, ...filters }: Filters): object {
  filters.status?.forEach((status) => check("status", status, STATUSES));
  return { ...filters, limit: limit === undefined ? undefined : toCount(limit) };
}

function check(name: string, value: string | undefined, known: string[]) {
  if (value !== undefined && !known.includes(value)) throw refusal(`There is no ${name} ${value}. Choose one of: ${known.join(", ")}`);
}

function toCount(text: string): number {
  if (!/^\d+$/.test(text)) throw refusal(`${text} is no number`);
  return Number(text);
}

function withLog(task: Full, all: boolean): Full & { log_entries: number } {
  return { ...task, log: all ? task.log : task.log.slice(-LOG_ENTRIES), log_entries: task.log.length };
}

function line({ number, title, status, priority, chat, parent, parts, steps: [done, all], waits_for }: Brief): string {
  const facts = [
    chat ? `“${chat.name}” works on it` : status,
    priority,
    parent && `part of ${parent.number}`,
    parts && `${parts[0]} of ${parts[1]} parts done`,
    all > 0 && `${done} of ${all} steps`,
    waits_for?.length && `waits for ${waits_for.join(", ")}`,
  ];
  return `${number} ${title} (${facts.filter(Boolean).join(", ")})`;
}

function milestoneLine({ name, state, date, project, tasks: [done, all], working }: Milestone): string {
  const facts = [state === "finished" && state, `${done} of ${all} tasks done`, working > 0 && `${working} in work`, date && `until ${date}`, project];
  return `${name} (${facts.filter(Boolean).join(", ")})`;
}

function milestoneChanged(milestone: Milestone, what: string) {
  const { description, ...json } = milestone;
  return { text: `${what} the milestone ${milestoneLine(milestone)}`, json };
}

function describeEdits({ changed, same }: EditedAll) {
  // They can differ, because a task keeps what it has already.
  const texts = changed.flatMap(({ changes }) => changes.map(({ field, from, to }) => `${field.replace("_", " ")} ${to ?? (from && field !== "milestone" && field !== "parent" ? `without ${from}` : "none")}`));
  const lines = [
    changed.length > 0 && `Changed ${changed.length} tasks: ${[...new Set(texts)].join(", ")}`,
    ...changed.map((task) => `- ${line(task)}`),
    same.length > 0 && `No change: ${same.join(", ")}`,
  ];
  const json = { changed: changed.map(({ number, title, status, changes }) => ({ number, title, status, changes })), same };
  return { text: lines.filter(Boolean).join("\n"), json };
}

function describeFound({ tasks, count, kept_here, notes }: Found) {
  const rows = tasks.map((task) => `- ${line(task)}${task.quote ? `\n  ${task.quote}` : ""}`).join("\n");
  const more = count > tasks.length && `These are ${tasks.length} of ${count}. Use --limit for more.`;
  const text = [rows || "No task matches.", more, ...notes].filter(Boolean).join("\n\n");
  return { text, json: { tasks, count, kept_here, notes } };
}

function describeSteps(steps: Step[]): string {
  return steps.map(({ number, text, state }) => `${number}. ${MARKS[state]} ${text}`).join("\n");
}

function describe(task: Full, allLog: boolean): string {
  const links = [
    ["Parts", task.children],
    ["Blocked by", task.blocked_by],
    ["Blocks", task.blocks],
    ["Related", task.related],
  ] as [string, Linked[]][];
  const { reason, milestone, milestone_from, parent, labels, project } = task;
  const facts = {
    Reason: reason,
    "Part of": parent && `${parent.number} ${parent.title} (${parent.status})`,
    Milestone: milestone && (milestone_from ? `${milestone}, from ${milestone_from}` : milestone),
    Labels: labels?.join(", "),
    Project: project,
  };
  const { log } = withLog(task, allLog);
  const parts = [
    [line(task), ...linearLines(task), ...Object.entries(facts).flatMap(([name, value]) => (value ? [`${name}: ${value}`] : []))].join("\n"),
    ...TEXTS.flatMap((name) => (task[name] ? [`## ${name[0].toUpperCase()}${name.slice(1)}\n${task[name]}`] : [])),
    task.todo.length > 0 && `## Steps\n${describeSteps(task.todo)}`,
    ...links.flatMap(([name, tasks]) =>
      tasks.length ? [`## ${name}\n${tasks.map(({ number, title, status }) => `- ${number} ${title} (${status})`).join("\n")}`] : [],
    ),
    `## Log\n${log.map(({ time, by, text }) => `- ${time} ${by}: ${text}`).join("\n")}`,
    `Version of the texts: ${task.version}`,
  ];
  return parts.filter(Boolean).join("\n\n");
}

function linearLines({ linear }: Full): string[] {
  if (!linear) return [];
  return [linear.url && `Linear: ${linear.url}`, linear.fault && `Linear did not take the last change: ${linear.fault}`].filter(Boolean) as string[];
}

function noteOf({ task, is_helper, former }: Own): string {
  if (task) return is_helper && !task.is_yours ? "The agent that you work for has this task. You can read it" : "You work on this task";
  if (is_helper) return "The agent that you work for has no task";
  if (!former) return "You have no task. `circus tasks ls` lists the open ones";
  if (!former.chat && (former.status === "next" || former.status === "backlog")) {
    return `You had ${former.number} ${former.title}, and it is free now. To go on with it, run \`circus work --task ${former.number}\``;
  }
  const now = former.chat ? `“${former.chat.name}” works on it now` : `it is ${former.status} now`;
  return `You had ${former.number} ${former.title}, and ${now}. Do not go on with it`;
}

function describeOwn(own: Own, allLog: boolean): string {
  const steps = own.todo.length > 0 && `Your steps:\n${describeSteps(own.todo)}`;
  return [`${noteOf(own)}.`, own.task && describe(own.task, allLog), steps].filter(Boolean).join("\n\n");
}

function refusal(message: string): Error {
  return Object.assign(new Error(message), { kind: "invalid_params", hint: "see `circus tasks --help` and `circus todo --help`" });
}

function describeCopy({ project, linear, copies, rounds, waits, refused }: CopyState) {
  if (!linear) return `Linear gets no copy of the tasks of ${project}.`;
  const last = rounds.ended ? `The last round was at ${rounds.ended}` : "There was no round yet";
  return [
    copies
      ? `Linear gets a copy of the tasks of ${project} in its project ${linear}, every ${rounds.minutes} minutes. ${waits} changed tasks wait.`
      : `Linear gets no copy of the tasks of ${project}. What is there already stays.`,
    `${last}${rounds.fault ? `, and it stopped early: ${rounds.fault}. The next one goes on` : ""}.`,
    ...refused.map((task) => `Linear did not take ${task}`),
  ].join("\n");
}

function describeSends({ project, linear, sends, rounds }: CopyState) {
  const { new: added, changed } = sends!;
  return [
    `Nothing went to Linear yet. The copy of ${project} would send this to its project ${linear}:`,
    `${added.length} new issues`,
    ...added.map((task) => `- ${task}`),
    `${changed.length} changed issues`,
    ...changed.map((task) => `- ${task}`),
    `Later it sends the changes every ${rounds.minutes} minutes.`,
    `Show this to the user. Only after a yes, run the same command with --confirm ${added.length + changed.length}.`,
  ].join("\n");
}
