// Routines: work that a clown does at set times. The agent host keeps them and starts their runs. Here are only the
// commands of the clown and their texts.

type Context = { terminal: string | null };
type Option = { value?: string; description: string };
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
type When =
  | { kind: "once"; date: string; time: string }
  | { kind: "every"; count: number; unit: "minutes" | "hours" }
  | { kind: "days"; days: number[]; time: string };
type Run = { state: "opening" | "running" | "waiting" | "done" | "failed"; started: string; text: string | null };
type Routine = {
  id: string;
  version: number;
  name: string;
  task: string;
  when: When;
  tell: "all" | "important" | "failures";
  clean: boolean;
  model: string | null;
  level: string | null;
  next: string | null;
  paused: "user" | "clown" | "failures" | "over" | null;
};
type Listed = Routine & { runs: Run[] };
type Fields = {
  task?: string;
  at?: string;
  days?: string;
  date?: string;
  every?: string;
  tell?: string;
  start?: string;
  model?: string;
  level?: string;
  reason?: string;
};

/** The number of a day is its place. */
const DAYS = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
const GROUPS: Record<string, number[]> = { daily: [0, 1, 2, 3, 4, 5, 6], weekdays: [1, 2, 3, 4, 5], weekend: [0, 6] };
const TELLS = { all: "tells each result", important: "tells important results and failures", failures: "tells failures" };
const PAUSES = {
  user: "off, your user turned it off",
  clown: "off, you turned it off",
  failures: "off after three failures",
  over: "over, its time was there",
};
const STARTS = ["fork", "clean"];
/** The option that gives a routine the model or the level of the clown again. */
const DEFAULT = "default";

const FIELDS: Record<string, Option> = {
  at: { value: "TIME", description: "The time of day, such as 08:30, together with --days or --date" },
  days: { value: "DAYS", description: `daily, weekdays, weekend or days such as ${DAYS[1]},${DAYS[4]}` },
  date: { value: "DATE", description: "Only once, on this day, such as 2027-01-31" },
  every: { value: "TIME", description: "An interval, such as 30m or 2h, instead of --at" },
  tell: {
    value: "WHAT",
    description: "all, important or failures: which results your user gets in the chat (default: all). Change it only if your user asks",
  },
  start: {
    value: "HOW",
    description: "fork or clean: whether a run knows your chat (default: fork)",
  },
  model: { value: "MODEL", description: `Another model than yours, or ${DEFAULT}` },
  level: { value: "LEVEL", description: `Another reasoning level than yours, or ${DEFAULT}` },
  reason: { value: "TEXT", description: "Why you do it by yourself. Your user sees it. Leave it out if your user asked" },
};

export default function routines(core: Core) {
  const terminalOf = async (context: Context) => (await core.ownAgent(context)) ?? "";
  const list = async (context: Context) =>
    core.host<Listed[]>("GET", `/routines?terminal=${encodeURIComponent(await terminalOf(context))}`);
  const find = async (context: Context, name: string) => {
    const all = await list(context);
    const found = all.find((routine) => routine.name.toLowerCase() === name.trim().toLowerCase());
    if (found) return found;
    const names = all.map((routine) => routine.name).join(", ") || "none";
    throw Object.assign(refusal(`You have no routine ${name}. Your routines: ${names}`), { kind: "not_found" });
  };
  const change = async (context: Context, name: string, wanted: object) => {
    const { id, version } = await find(context, name);
    const body = { version, terminal: await terminalOf(context), ...wanted };
    return core.host<Routine>("PATCH", `/routines/${id}`, body);
  };
  const changed = (what: string, routine: Routine) => ({ text: `${what} ${line(routine)}`, json: routine });

  core.addCommand("routines ls", {
    description: "List your routines, if you are a clown, with their next start and their last run",
    options: {},
    async run(_, context) {
      const all = await list(context);
      const text = all.map(describe).join("\n\n") || "You have no routines. Make one with `circus routines new`.";
      return { text, json: { routines: all } };
    },
  });
  core.addCommand<Fields & { name: string; task: string }>("routines new <name> <task>", {
    description:
      "Make a routine: work that you do at set times, also while your user is away. Each run is a chat of its own, and " +
      "its last message comes into this chat. It is on at once",
    options: FIELDS,
    async run({ name, task, reason, ...fields }, context) {
      const when = toWhen(fields);
      if (!when) throw refusal("Say when it starts: --at with --days or --date, or --every");
      const routine = { name, task, when, ...toChanges(fields) };
      const body = { terminal: await terminalOf(context), reason, routine };
      return changed("Made", await core.host<Routine>("POST", "/routines", body));
    },
  });
  core.addCommand<Fields & { name: string; rename?: string }>("routines edit <name>", {
    description: "Change a routine",
    options: {
      rename: { value: "NAME", description: "A new name" },
      task: { value: "TEXT", description: "What to do. It replaces the old text" },
      ...FIELDS,
    },
    async run({ name, rename, task, reason, ...fields }, context) {
      const when = toWhen(fields);
      const changes = { ...(rename && { name: rename }), ...(task && { task }), ...(when && { when }), ...toChanges(fields) };
      if (!Object.keys(changes).length) throw refusal("Nothing to change. See `circus routines edit --help`");
      return changed("Changed", await change(context, name, { changes, reason }));
    },
  });
  core.addCommand<{ name: string }>("routines on <name>", {
    description: "Let a routine start by itself again",
    options: {},
    run: async ({ name }, context) => changed("On:", await change(context, name, { on: true })),
  });
  core.addCommand<{ name: string }>("routines off <name>", {
    description: "Stop the starts of a routine. It stays in the list, and a run that works goes on",
    options: {},
    run: async ({ name }, context) => changed("Off:", await change(context, name, { on: false })),
  });
  core.addCommand<{ name: string }>("routines run <name>", {
    description: "Start a routine now, also one that is off",
    options: {},
    async run({ name }, context) {
      const { id, name: known } = await find(context, name);
      const run = await core.host<Run>("POST", `/routines/${id}/run`);
      return { text: `${known} works now. Its result comes into your chat`, json: run };
    },
  });
  core.addCommand<{ name: string }>("routines rm <name>", {
    description: "Delete a routine and its runs",
    options: {},
    async run({ name }, context) {
      const { id, version, name: known } = await find(context, name);
      await core.host("DELETE", `/routines/${id}?version=${version}`);
      return { text: `Deleted ${known}`, json: { id, name: known } };
    },
  });
  core.addCommand("routines important", {
    description: "In a run of a routine: your user must see its result soon",
    options: {},
    async run(_, context) {
      await core.host("POST", "/routines/mark", { terminal: await terminalOf(context) });
      return { text: "The result of this run is important", json: { important: true } };
    },
  });
  core.addCommand<{ reason: string }>("routines failed <reason>", {
    description: "In a run of a routine: you cannot do the task. Your user sees the reason. Three failures in a row turn the routine off",
    options: {},
    async run({ reason }, context) {
      await core.host("POST", "/routines/mark", { terminal: await terminalOf(context), failed: reason });
      return { text: "This run counts as failed. End your turn now", json: { failed: reason } };
    },
  });
}

function toWhen({ at, days, date, every }: Fields): When | null {
  if (every) {
    if (at || days || date) throw refusal("Use --every alone, without --at, --days and --date");
    const [, count, unit] = /^(\d+)\s*(m|h)$/.exec(every.trim()) ?? [];
    if (!count) throw refusal("--every is a number with m or h, such as 30m or 2h");
    return { kind: "every", count: Number(count), unit: unit === "m" ? "minutes" : "hours" };
  }
  if (!at && !days && !date) return null;
  if (!at || Boolean(days) === Boolean(date)) throw refusal("Use --at together with --days or with --date");
  return date ? { kind: "once", date, time: at } : { kind: "days", days: toDays(days!), time: at };
}

function toDays(text: string): number[] {
  const words = text.toLowerCase().split(/[\s,]+/).filter(Boolean);
  const days = words.flatMap((word) => GROUPS[word] ?? [DAYS.indexOf(word.slice(0, 3))]);
  if (!days.length || days.includes(-1)) {
    throw refusal(`--days is ${Object.keys(GROUPS).join(", ")} or some of ${DAYS.join(",")}`);
  }
  return [...new Set(days)].sort();
}

function toChanges({ tell, start, model, level }: Fields) {
  if (tell && !(tell in TELLS)) throw refusal(`--tell is ${Object.keys(TELLS).join(", ")}`);
  if (start && !STARTS.includes(start)) throw refusal(`--start is ${STARTS.join(" or ")}`);
  const own = (value: string) => (value === DEFAULT ? null : value);
  return {
    ...(tell && { tell }),
    ...(start && { clean: start === "clean" }),
    ...(model && { model: own(model) }),
    ...(level && { level: own(level) }),
  };
}

function describe(routine: Listed): string {
  const [last] = routine.runs;
  const { tell, clean, model, level, task } = routine;
  const how = [TELLS[tell], clean && "does not know your chat", model, level].filter(Boolean).join(", ");
  const run = last && `Last run: ${local(last.started)}, ${last.state}${last.state === "failed" ? `: ${last.text}` : ""}`;
  return [line(routine), `  ${how}`, run && `  ${run}`, ...task.split("\n").map((text) => `  | ${text}`)]
    .filter(Boolean)
    .join("\n");
}

function line({ name, when, next, paused }: Routine): string {
  const state = paused ? PAUSES[paused] : next ? `next at ${local(next)}` : "off";
  return `${name}: ${sentence(when)} (${state})`;
}

function sentence(when: When): string {
  if (when.kind === "once") return `once, ${when.date} at ${when.time}`;
  if (when.kind === "every") return `every ${when.count} ${when.unit}`;
  const group = Object.entries(GROUPS).find(([, days]) => String(days) === String(when.days))?.[0];
  return `${group ?? when.days.map((day) => DAYS[day]).join(", ")} at ${when.time}`;
}

/** In the time of this computer, as the schedule. */
function local(time: string): string {
  const date = new Date(time);
  const two = (number: number) => String(number).padStart(2, "0");
  const day = [date.getFullYear(), two(date.getMonth() + 1), two(date.getDate())].join("-");
  return `${day} ${two(date.getHours())}:${two(date.getMinutes())}`;
}

function refusal(message: string): Error {
  return Object.assign(new Error(message), { kind: "invalid_params", hint: "see `circus routines --help`" });
}
