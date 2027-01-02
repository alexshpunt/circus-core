// Helpers: the agents that an agent starts for its own work, each in a chat of its own. Circus Core keeps who follows
// whom, delivers the messages and ends the helpers. Here is only how one starts, and by which profile.
import { resolve } from "node:path";

// Without this a copy goes on with the work of its original, which it remembers as its own.
const COPY =
  "You are a helper now: a copy of the agent that wrote the conversation above. The original goes on with " +
  "its own work, so do not continue what it was doing. Do only this task, then end your turn with the result.\n\n" +
  "Your task: ";
/** The extension of the interface that edits the profiles. While it is off, the agents have none. */
const WORKFLOW = "workflow";

type Context = { folder: string; terminal: string | null; caller: string };
type Option = { value?: string; multiple?: boolean; description: string };
type Command<Args> = {
  description: string;
  options: Record<string, Option>;
  run(args: Args, context: Context): Promise<{ text: string; json: object }>;
};
type Core = {
  addCommand<Args>(usage: string, command: Command<Args>): void;
  call<Result>(method: string, params: object): Promise<Result>;
  host<Result>(method: string, path: string, body?: object): Promise<Result>;
  ownAgent(context: Context): Promise<string | null>;
};
type Helper = { terminal: string; agent: string; fallback_because?: string; untitled_because?: string };
type Choice = { agent: string; model?: string; effort?: string };
/** A kind of helper that the user described. An agent chooses one by its description. */
type Profile = Choice & {
  name: string;
  description: string;
  /** Runs if the first choice cannot start. */
  fallback?: Choice;
  /** Go to the helper before its task. */
  instructions?: string;
};
type Wanted = {
  owner?: string;
  agent?: string;
  folder: string;
  title?: string;
  fork: boolean;
  model?: string;
  options: Record<string, string>;
};
type Start = {
  message: string;
  title?: string;
  profile?: string;
  agent?: string;
  fork?: boolean;
  cwd?: string;
  model?: string;
  effort?: string;
  set?: string[];
};
type Refusal = Error & { kind?: string; hint?: string };

export default function helpers(core: Core) {
  core.addCommand("agents start <message>", {
    description:
      "Start an agent in a chat of its own and give it a task. When an agent runs this, the new one is its helper: " +
      "each stop comes back as a message.",
    options: {
      title: {
        value: "TITLE",
        description: "A few words that name its chat for your user. Without it, the chat shows the start of the task",
      },
      profile: {
        value: "NAME",
        description: "One of `circus agents profiles`: it sets the agent, the model and the effort. Your own options win",
      },
      agent: { value: "AGENT", description: "claude, codex, opencode, pi or an agent that the user added (default: the same as yours)" },
      fork: { description: "Let the helper start with your whole conversation" },
      cwd: { value: "CWD", description: "Its folder (default: this one)" },
      model: { value: "MODEL", description: "The model, or a part of its name that only one model has" },
      effort: { value: "EFFORT", description: "How much it thinks, such as low or high" },
      set: { value: "OPTION=VALUE", multiple: true, description: "Another option of the agent" },
    },
    run: (args: Start, context: Context) => start(core, args, context),
  });
  core.addCommand("agents profiles", {
    description: "The kinds of helpers that your user described, for `circus agents start --profile`",
    options: {},
    run: () => listProfiles(core),
  });
}

async function start(core: Core, args: Start, context: Context) {
  const { folder, caller } = context;
  const options = Object.fromEntries((args.set ?? []).map(readOption));
  if (args.effort) options.effort = args.effort;
  // A person at a shell needs no messages about a helper.
  const owner = (await core.ownAgent(context)) ?? undefined;
  const wanted = {
    owner,
    agent: args.agent,
    folder: resolve(folder, args.cwd ?? "."),
    title: args.title,
    fork: args.fork ?? false,
    model: args.model,
    options,
  };
  const profile = args.profile === undefined ? undefined : await findProfile(core, args.profile);
  const helper = profile ? await startByProfile(core, wanted, profile) : await startChat(core, wanted);

  const assigned = profile?.instructions ? `${profile.instructions}\n\n${args.message}` : args.message;
  const task = assigned + (owner ? await tellTask(core, owner) : "");
  const letter = { terminal: helper.terminal, text: args.fork ? COPY + task : task, caller };
  let sent: object;
  try {
    if (owner) await core.call<object>("terminal.follow", { terminal: helper.terminal, owner, ends_with_owner: true });
    // Typed in, so that the helper sees who writes. A prompt over the host is a message of the user.
    sent = await core.call<object>("terminal.send", letter);
  } catch (error) {
    (error as Error).message = `${helper.terminal} runs, but did not get its task: ${(error as Error).message}`;
    throw error;
  }

  const news = owner
    ? "Its stops come to you as messages: end your turn when you have nothing else to do"
    : "Nobody follows it";
  const fallback = helper.fallback_because ? ` This is the fallback: ${helper.fallback_because}.` : "";
  const untitled = helper.untitled_because ? " It did not take the title." : "";
  return {
    text: `${helper.terminal} works (${helper.agent}).${fallback}${untitled} ${news}.`,
    json: { ...helper, followed: owner !== undefined, sent },
  };
}

/** A helper can read the task that it helps with. */
async function tellTask(core: Core, owner: string): Promise<string> {
  try {
    type Own = { task: { number: string; title: string } | null };
    const { task } = await core.host<Own>("POST", "/tasks/own", { terminal: owner });
    return task ? `\n\n(This belongs to ${task.number}: ${task.title}. \`circus tasks show ${task.number}\` shows it.)` : "";
  } catch {
    // The helper can do its work without it.
    return "";
  }
}

function readOption(text: string): [string, string] {
  const at = text.indexOf("=");
  if (at < 0) throw refusal("usage", `--set ${text} has no value`, "write it as OPTION=VALUE");
  return [text.slice(0, at), text.slice(at + 1)];
}

async function startByProfile(core: Core, wanted: Wanted, profile: Profile): Promise<Helper> {
  try {
    return await startChat(core, withChoice(wanted, profile));
  } catch (error) {
    // The fallback stands in for the choice of the user, and not for one of the agent.
    if (!profile.fallback || wanted.agent || wanted.model) throw error;
    const reason = (error as Error).message;
    try {
      return { ...(await startChat(core, withChoice(wanted, profile.fallback))), fallback_because: reason };
    } catch (second) {
      (second as Error).message = `${reason}\nThe fallback did not start either: ${(second as Error).message}`;
      throw second;
    }
  }
}

/** Adds what the agent did not choose itself. */
function withChoice(wanted: Wanted, { agent, model, effort }: Choice): Wanted {
  // Another agent has other models.
  if (wanted.agent && wanted.agent !== agent) return wanted;
  const options = effort ? { effort, ...wanted.options } : wanted.options;
  return { ...wanted, agent, model: wanted.model ?? model, options };
}

/** The profiles that agents can use now, in the order of the user. */
async function readProfiles(core: Core): Promise<Profile[]> {
  type Answer = { settings: { extensions_off: string[]; profiles: Profile[] } };
  const { settings } = await core.host<Answer>("GET", "/settings");
  return settings.extensions_off.includes(WORKFLOW) ? [] : settings.profiles;
}

async function findProfile(core: Core, name: string): Promise<Profile> {
  const profiles = await readProfiles(core);
  const wanted = name.trim().toLowerCase();
  const found = profiles.find((profile) => profile.name.toLowerCase() === wanted);
  if (found) return found;
  const names = profiles.map((profile) => profile.name).join(", ");
  const others = names ? `Choose one of: ${names}` : "Your user has none";
  throw refusal("invalid_params", `There is no profile ${name}. ${others}`, "see `circus agents profiles`");
}

async function listProfiles(core: Core) {
  const profiles = await readProfiles(core);
  const text = profiles.map(aboutProfile).join("\n");
  return { text: text || "There are no profiles. Your user adds them in Circus: Settings, Workflow.", json: { profiles } };
}

function aboutProfile(profile: Profile): string {
  const runs = ({ agent, model, effort }: Choice) => [agent, model, effort].filter(Boolean).join(", ");
  const fallback = profile.fallback ? ` (or ${runs(profile.fallback)})` : "";
  return `${profile.name}: ${profile.description}\n  ${runs(profile)}${fallback}`;
}

async function startChat(core: Core, wanted: Wanted): Promise<Helper> {
  try {
    return await core.host<Helper>("POST", "/helpers", wanted);
  } catch (error) {
    if ((error as Refusal).kind === "invalid_params") (error as Refusal).hint = "see `circus agents start --help`";
    throw error;
  }
}

function refusal(kind: string, message: string, hint: string): Refusal {
  return Object.assign(new Error(message), { kind, hint });
}
