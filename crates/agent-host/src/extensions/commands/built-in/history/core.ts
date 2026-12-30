// History: an agent finds what happened in the chats of its user, also in its own chat before a compaction. The agent host
// searches and decides what the agent can read. Here are only the commands and their texts.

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
type Chat = { agent: string; session: string; name: string; project: string | null; gone: string | null };
type Step = { id: string; from: string; title?: string | null; failed?: boolean; time: string | null };
type Hit = Step & { chat: Chat; quote: string };
type Found = { hits: Hit[]; count: number; chats: number; notes: string[] };
type Shown = Step & { text: string };
type Around = { chat: Chat; before: Shown[]; step: Shown; part: number; parts: number; after: Shown[] };
type Search = {
  words: string[];
  project?: string;
  agent?: string;
  chat?: string;
  own?: boolean;
  since?: string;
  until?: string;
  messages?: boolean;
  failed?: boolean;
  limit?: string;
};

const UNITS: Record<string, number> = { m: 60_000, h: 3_600_000, d: 86_400_000, w: 604_800_000 };
const WRITERS: Record<string, string> = {
  user: "User",
  agent: "Agent",
  step: "Step",
  circus: "Circus",
  compaction: "Summary of the context",
};

export default function history(core: Core) {
  core.addCommand<Search>("history search <words...>", {
    description:
      "Find what happened in the chats of your user: in messages, commands and their results. " +
      "It also finds what your own chat lost when its context was compacted",
    options: {
      own: { description: "Only your own chat" },
      project: { value: "NAME", description: "Only a project with this in its name" },
      chat: { value: "CHAT", description: "Only chats with this in their name, or one chat as AGENT/CHAT" },
      agent: { value: "AGENT", description: "Only chats of claude, codex, opencode or pi" },
      since: { value: "TIME", description: "From this time: 30m, 12h, 3d, 2w, 2026-12-24 or 2026-12-24T18:30" },
      until: { value: "TIME", description: "Before this time, in the same forms" },
      messages: { description: "Only messages, without commands and other steps" },
      failed: { description: "Only steps that failed" },
      limit: { value: "N", description: "How many results to print (default: 10, at most 100)" },
    },
    async run(args, context) {
      if (args.messages && args.failed) throw refusal("--messages and --failed exclude each other");
      const found = await core.host<Found>("POST", "/history/search", {
        ...args,
        since: args.since && toTime(args.since),
        until: args.until && toTime(args.until),
        limit: args.limit === undefined ? undefined : toCount(args.limit, "limit"),
        terminal: await core.ownAgent(context),
      });
      return { text: describeFound(found), json: found };
    },
  });
  core.addCommand<{ id: string; around?: string; part?: string }>("history show <id>", {
    description: "Show a step or a message that `hc history search` found, with the steps around it",
    options: {
      around: { value: "N", description: "How many steps to show before and after it (default: 3, at most 30)" },
      part: { value: "N", description: "The next part of a long step" },
    },
    async run({ id, around, part }, context) {
      const shown = await core.host<Around>("POST", "/history/show", {
        id,
        around: around === undefined ? undefined : toCount(around, "around"),
        part: part === undefined ? undefined : toCount(part, "part"),
        terminal: await core.ownAgent(context),
      });
      return { text: describeStep(shown), json: shown };
    },
  });
}

/** A length of time counts back from now. A time without a zone is one of this computer. */
function toTime(text: string): string {
  const length = /^(\d+)([mhdw])$/.exec(text);
  const day = /^\d{4}-\d{2}-\d{2}$/.test(text);
  const time = length ? new Date(Date.now() - Number(length[1]) * UNITS[length[2]]) : new Date(day ? `${text}T00:00` : text);
  if (Number.isNaN(time.getTime())) throw refusal(`${text} is no time. Write it as 3d or 2026-12-24T18:30`);
  return time.toISOString();
}

function toCount(text: string, option: string): number {
  if (!/^\d+$/.test(text)) throw refusal(`--${option} needs a number, not ${text}`);
  return Number(text);
}

function describeFound({ hits, count, chats, notes }: Found): string {
  if (!count) return ["Nothing has all these words. Try fewer or other words.", ...notes].join(" ");
  const parts = [...Map.groupBy(hits, ({ chat }) => `${chat.agent}/${chat.session}`).values()].map((hits) =>
    [describeChat(hits[0].chat), ...hits.map((hit) => `- ${describe(hit)}\n  ${hit.quote}`)].join("\n"),
  );
  const more = count > hits.length;
  const total = `${count} ${count === 1 ? "result" : "results"} in ${chats} ${chats === 1 ? "chat" : "chats"}`;
  const last = hits.at(-1)?.time;
  const next = more
    ? `These are the newest ${hits.length}. ${last ? `Older ones: --until ${last}` : "Use --limit for more"}`
    : "";
  return [
    [total, next].filter(Boolean).join(". ") + ".",
    ...parts,
    "Read one with `hc history show ID`. In an answer, [words](#step-ID) is a link to it for your user.",
    ...notes,
  ].join("\n\n");
}

function describeChat({ name, project, agent, gone }: Chat): string {
  return `“${name}” (${[agent, project && `project ${project}`, gone].filter(Boolean).join(", ")})`;
}

function describe({ id, from, title, failed, time }: Step): string {
  const what = [title ? title.split("\n")[0].slice(0, 100) : WRITERS[from], failed && "failed"].filter(Boolean).join(", ");
  return [time && toLocal(time), what, id].filter(Boolean).join(" · ");
}

function toLocal(time: string): string {
  const date = new Date(time);
  const two = (number: number) => String(number).padStart(2, "0");
  const day = [date.getFullYear(), two(date.getMonth() + 1), two(date.getDate())].join("-");
  return `${day} ${two(date.getHours())}:${two(date.getMinutes())}`;
}

function describeStep({ chat, before, step, part, parts, after }: Around): string {
  const brief = (steps: Shown[]) => steps.map((step) => `- ${describe(step)}\n  ${step.text}`).join("\n");
  const next = part < parts ? ` Continue with --part ${part + 1}.` : "";
  return [
    describeChat(chat),
    before.length && `Before it:\n${brief(before)}`,
    `>>> ${describe(step)}\n${step.text}`,
    parts > 1 && `Part ${part} of ${parts}.${next}`,
    after.length && `After it:\n${brief(after)}`,
  ]
    .filter(Boolean)
    .join("\n\n");
}

function refusal(message: string): Error {
  return Object.assign(new Error(message), { kind: "invalid_params", hint: "see `hc history --help`" });
}
