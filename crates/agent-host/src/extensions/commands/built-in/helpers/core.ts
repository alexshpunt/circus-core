// Helpers: the agents that an agent starts for its own work, each in a chat of its own. Herdr Core keeps who follows
// whom, delivers the messages and ends the helpers. Here is only how one starts.
import { resolve } from "node:path";

// Without this a copy goes on with the work of its original, which it remembers as its own.
const COPY =
  "You are a helper now: a copy of the agent that wrote the conversation above. The original goes on with " +
  "its own work, so do not continue what it was doing. Do only this task, then end your turn with the result.\n\n" +
  "Your task: ";
/** An agent can run its commands in terminals of their own, below its terminal. */
const MAX_DEPTH = 8;
/** The address of a terminal on this machine. */
const LOCAL = /^t[0-9a-z]+$/;

type Context = { folder: string; terminal?: string; caller: string };
type Option = { value?: string; multiple?: boolean; description: string };
type Command<Args> = {
  description: string;
  options: Record<string, Option>;
  run(args: Args, context: Context): Promise<{ text: string; json: object }>;
};
type Core = {
  addCommand<Args>(usage: string, command: Command<Args>): void;
  call<Result>(method: string, params: object): Promise<Result>;
  host<Result>(method: string, path: string, body: object): Promise<Result>;
};
/** A terminal has a status if an agent runs in it. */
type Terminal = { status?: object | null; parent?: string | null };
type Helper = { terminal: string; agent: string };
type Start = {
  message: string;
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
      agent: { value: "AGENT", description: "claude, codex, opencode or pi (default: the same as yours)" },
      fork: { description: "Let the helper start with your whole conversation" },
      cwd: { value: "CWD", description: "Its folder (default: this one)" },
      model: { value: "MODEL", description: "The model, or a part of its name that only one model has" },
      effort: { value: "EFFORT", description: "How much it thinks, such as low or high" },
      set: { value: "OPTION=VALUE", multiple: true, description: "Another option of the agent" },
    },
    run: (args: Start, context: Context) => start(core, args, context),
  });
}

async function start(core: Core, args: Start, { folder, terminal, caller }: Context) {
  const options = Object.fromEntries((args.set ?? []).map(readOption));
  if (args.effort) options.effort = args.effort;
  const owner = await ownAgent(core, terminal);
  const helper = await startChat(core, {
    owner,
    agent: args.agent,
    folder: resolve(folder, args.cwd ?? "."),
    fork: args.fork ?? false,
    model: args.model,
    options,
  });

  const letter = {
    terminal: helper.terminal,
    text: args.fork ? COPY + args.message : args.message,
    caller,
  };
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
  return {
    text: `${helper.terminal} works (${helper.agent}). ${news}.`,
    json: { ...helper, followed: owner !== undefined, sent },
  };
}

function readOption(text: string): [string, string] {
  const at = text.indexOf("=");
  if (at < 0) throw refusal("usage", `--set ${text} has no value`, "write it as OPTION=VALUE");
  return [text.slice(0, at), text.slice(at + 1)];
}

async function startChat(core: Core, wanted: object): Promise<Helper> {
  try {
    return await core.host<Helper>("POST", "/helpers", wanted);
  } catch (error) {
    if ((error as Refusal).kind === "invalid_params") (error as Refusal).hint = "see `hc agents start --help`";
    throw error;
  }
}

/** The agent that runs this command. A person at a shell needs no messages about a helper. */
async function ownAgent(core: Core, terminal?: string): Promise<string | undefined> {
  let next = terminal;
  for (let depth = 0; next && depth < MAX_DEPTH; depth += 1) {
    let found: Terminal;
    try {
      found = await core.call<Terminal>("terminal.get", { terminal: next });
    } catch (error) {
      if ((error as Refusal).kind === "not_found") return undefined;
      throw error;
    }
    if (found.status) return next;
    // An agent on another machine cannot own a helper on this one.
    next = found.parent && LOCAL.test(found.parent) ? found.parent : undefined;
  }
  return undefined;
}

function refusal(kind: string, message: string, hint: string): Refusal {
  return Object.assign(new Error(message), { kind, hint });
}
