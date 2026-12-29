// The programs that Circus brings to all agents, as commands of `hc`. The agent host installs them after its start:
// src/programs of its crate has the list.
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

type Context = { terminal: string | null };
type Program = { file: string; env?: Record<string, string> };
type Core = {
  addProgram(name: string, program: { description: string; start(context: Context): Promise<Program> }): void;
  ownChat(context: Context): Promise<{ agent: string; session: string } | null>;
};

/** The host writes this file into `<its folder>/built-in/programs`. */
const PROGRAMS = join(import.meta.dirname, "../../programs/bin");

export default function programs(core: Core) {
  core.addProgram("browser", {
    description: "Use web pages in a browser of your own",
    start: async (context) => ({
      file: await installed("browser"),
      env: await ownSession(core, context, "AGENT_BROWSER_SESSION"),
    }),
  });
  core.addProgram("desktop", {
    description: "Use the windows of the programs on the Windows desktop of the user",
    start: async (context) => ({
      file: await installed("desktop"),
      env: await ownSession(core, context, "DESKTOP_AXI_SESSION"),
    }),
  });
  core.addProgram("github", {
    description: "Work with GitHub under the account that the user selected",
    start: async () => ({ file: await installed("github") }),
  });
  core.addProgram("linear", {
    description: "Work with the tasks and documents of Linear",
    start: async () => ({ file: await installed("linear") }),
  });
  core.addProgram("websearch", {
    description: "Search the web and pictures",
    start: async () => ({ file: await installed("websearch") }),
  });
}

/** Agents do not share a browser or the windows that they use. */
async function ownSession(core: Core, context: Context, variable: string): Promise<Record<string, string>> {
  const chat = await core.ownChat(context);
  return chat ? { [variable]: chat.session } : {};
}

async function installed(name: string) {
  const file = join(PROGRAMS, name);
  if (existsSync(file)) return file;
  const reason = await readFile(`${file}.failed`, "utf8").catch(() => undefined);
  throw reason === undefined
    ? unavailable(`hc ${name} is not installed yet`, "Circus installs it in the background after its start. Try again in some minutes")
    : unavailable(`hc ${name} is not here: ${reason}`, "Circus tries the install again by itself, also after its next start");
}

function unavailable(message: string, hint: string) {
  return Object.assign(new Error(message), { kind: "unavailable", hint });
}
