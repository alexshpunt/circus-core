// Instructions: what the user tells all agents and those of each project. The agent host has the texts and decides what
// an agent can change. Here are only the commands and their texts.
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";

type Context = { folder: string; terminal: string | null };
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
type Text = { place: string; project: string | null; version: number; text: string; is_brought?: boolean };
type Step = { version: number; time: string; what: string; by: { agent: string; session: string } | null };
type Where = { global?: boolean };
type Change = Where & { version?: string; file?: string; text?: string; old?: string; new?: string };

const GLOBAL: Option = { description: "Those for all projects, in place of those of your project" };
const VERSION: Option = { value: "N", description: "Required: the version that you read" };

export default function instructions(core: Core) {
  const ask = async <Result>(path: string, body: object, context: Context) =>
    core.host<Result>("POST", `/instructions/${path}`, { ...body, terminal: await core.ownAgent(context) });
  const toPlace = ({ global }: Where) => (global ? "global" : "own");

  core.addCommand<Where & { version?: string }>("instructions show", {
    description:
      "Print the instructions of your user that count for your chat, with the versions that a change needs: those for all " +
      "projects, and then those of the projects around your chat",
    options: {
      global: { description: "Only those for all projects" },
      version: { value: "N", description: "An older version of those of your project, or with --global of those for all" },
    },
    async run({ global, version }, context) {
      const isOne = global || version !== undefined;
      const body = { place: isOne ? toPlace({ global }) : undefined, version: version && toVersion(version, "show") };
      const shown = await ask<{ instructions: Text[] }>("show", body, context);
      return { text: shown.instructions.map(describe).join("\n\n"), json: shown };
    },
  });

  core.addCommand<Change>("instructions edit", {
    description:
      "Change the instructions of your project. All agents get the change at once, and your user sees it in the chat and can " +
      "undo it. Give --old and --new for a part, or the whole text with --text or --file",
    options: {
      version: { value: "N", description: "Required: the version that you read, and 0 if there are none yet" },
      old: { value: "TEXT", description: "A part that is there once" },
      new: { value: "TEXT", description: "What stands in its place. An empty one removes the part" },
      text: { value: "TEXT", description: "The whole new text in Markdown" },
      file: { value: "FILE", description: "Take the whole new text from this file" },
      global: GLOBAL,
    },
    async run({ version, ...change }, context) {
      const body = { place: toPlace(change), version: needVersion(version, "edit"), ...(await toEdit(change, context)) };
      return told("Changed", await ask<Text>("change", body, context));
    },
  });

  core.addCommand<Where & { version?: string }>("instructions clear", {
    description: "Remove the instructions of your project. Their versions stay, so it can be undone",
    options: { version: VERSION, global: GLOBAL },
    async run({ version, ...where }, context) {
      const body = { place: toPlace(where), version: needVersion(version, "clear"), text: "" };
      return told("Removed", await ask<Text>("change", body, context));
    },
  });

  core.addCommand<Where>("instructions history", {
    description: "List who changed the instructions of your project, and when",
    options: { global: GLOBAL },
    async run(where, context) {
      const { project, steps } = await ask<{ project: string | null; steps: Step[] }>("steps", { place: toPlace(where) }, context);
      const lines = steps.map(({ version, time, what, by }) => {
        const who = by ? `the chat ${by.agent}/${by.session}` : "the user";
        return `- ${version} · ${time.slice(0, 16)}Z · ${what} by ${who}`;
      });
      const text = lines.length ? [nameOf(project), ...lines].join("\n") : "There were no instructions yet.";
      return { text, json: { project, steps: steps.map(({ version, time, what, by }) => ({ version, time, what, by })) } };
    },
  });

  core.addCommand<Where & { version?: string }>("instructions undo", {
    description: "Take back the last change of the instructions of your project",
    options: { version: { value: "N", description: "Required: the version that this change made" }, global: GLOBAL },
    async run({ version, ...where }, context) {
      const body = { place: toPlace(where), version: needVersion(version, "undo") };
      return told("Undone", await ask<Text>("undo", body, context));
    },
  });
}

async function toEdit({ old, new: now, text, file }: Change, { folder }: Context): Promise<object> {
  const isPart = old !== undefined || now !== undefined;
  if (Number(isPart) + Number(text !== undefined) + Number(file !== undefined) !== 1) {
    throw refusal("Give --old with --new, or --text, or --file", "edit");
  }
  if (isPart) {
    if (old === undefined || now === undefined) throw refusal("--old and --new belong together", "edit");
    return { old, new: now };
  }
  return { text: file === undefined ? text : await contentOf(resolve(folder, file)) };
}

async function contentOf(file: string): Promise<string> {
  try {
    return await readFile(file, "utf8");
  } catch (error) {
    throw refusal(`${file} did not open: ${error instanceof Error ? error.message : error}`, "edit");
  }
}

/** An agent that did not read the text would write over the change of another one. */
function needVersion(version: string | undefined, command: string): number {
  if (version === undefined) throw refusal("--version is missing. `circus instructions show` tells it", command);
  return toVersion(version, command);
}

function toVersion(text: string, command: string): number {
  if (!/^\d{1,16}$/.test(text)) throw refusal(`--version needs a number, not ${text}`, command);
  return Number(text);
}

function nameOf(project: string | null): string {
  return project === null ? "For all projects" : `For the project “${project}”`;
}

function describe({ project, version, text, is_brought }: Text): string {
  return `${nameOf(project)} (${is_brought ? "from the computer of your user, only to read here" : `version ${version}`}):\n\n${text.trim() || "There are none."}`;
}

function told(what: string, { place, project, version }: Text): { text: string; json: object } {
  return { text: `${what}. ${nameOf(project)}, the version is now ${version}.`, json: { place, project, version } };
}

function refusal(message: string, command: string): Error {
  return Object.assign(new Error(message), {
    kind: "invalid_params",
    hint: `see \`circus instructions ${command} --help\``,
  });
}
