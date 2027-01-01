// The programs that Circus brings to all agents, as commands of `circus`. The agent host installs them after its start:
// src/programs of its crate has the list. The extension `websearch` has the one that searches the web.
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

type Context = { terminal: string | null };
type Program = { file: string; args?: string[]; env?: Record<string, string> };
type Core = {
  addProgram(name: string, program: { description: string; start(context: Context): Promise<Program> }): void;
  host(method: string, path: string): Promise<unknown>;
  ownAgent(context: Context): Promise<string | null>;
  ownChat(context: Context): Promise<{ agent: string; session: string } | null>;
};

/** The host writes this file into `<its folder>/built-in/programs`. */
const PROGRAMS = join(import.meta.dirname, "../../programs/bin");
/** The host keeps the list. */
const MCP_SERVERS = join(import.meta.dirname, "../../mcp/servers.json");

export default function programs(core: Core) {
  core.addProgram("codemode", {
    description: "Run JavaScript that reads and changes files, runs commands and asks language servers",
    start: async () => {
      // The installer does not bring it there.
      if (process.platform === "win32")
        throw unavailable("circus codemode does not work on Windows", "Use the tools of your own for files and commands");
      return { ...(await installed("codemode")), args: ["codemode"], env: { CODEMODE_MCP_SERVERS: MCP_SERVERS } };
    },
  });
  core.addProgram("browser", {
    description: "Use web pages in a browser of your own",
    start: async (context) => ({
      ...(await installed("browser")),
      env: await ownSession(core, context, "AGENT_BROWSER_SESSION"),
    }),
  });
  core.addProgram("desktop", {
    description: "Use the windows of the programs on the Windows desktop of the user",
    start: async (context) => ({
      ...(await installed("desktop")),
      env: { ...(await ownSession(core, context, "DESKTOP_AXI_SESSION")), ...(await ownName(core, context)) },
    }),
  });
  core.addProgram("github", {
    description: "Work with GitHub under the account that the user selected",
    start: () => installed("github"),
  });
  core.addProgram("linear", {
    description: "Work with the tasks and documents of Linear",
    start: () => installed("linear"),
  });
}

/** Agents do not share a browser or the windows that they use. */
async function ownSession(core: Core, context: Context, variable: string): Promise<Record<string, string>> {
  const chat = await core.ownChat(context);
  return chat ? { [variable]: chat.session } : {};
}

/** The desktop shows people which chat works there. A chat can get a new title, so each command tells it. */
async function ownName(core: Core, context: Context): Promise<Record<string, string>> {
  const terminal = await core.ownAgent(context);
  if (!terminal) return {};
  const number = { DESKTOP_AXI_NUMBER: terminal };
  try {
    const { title } = (await core.host("GET", `/terminals/${encodeURIComponent(terminal)}/chat`)) as { title: string | null };
    return title ? { ...number, DESKTOP_AXI_TITLE: title } : number;
  } catch (error) {
    // An agent that somebody started by hand has no chat.
    if ((error as { status?: number }).status === 404) return number;
    throw error;
  }
}

/** How to start a program. It throws the reason if the program is not there. On Windows, Node.js runs its command. */
export async function installed(name: string): Promise<Program> {
  const file = join(PROGRAMS, name);
  if (process.platform === "win32") {
    if (existsSync(`${file}.mjs`)) return { file: process.execPath, args: [`${file}.mjs`] };
  } else if (existsSync(file)) {
    return { file };
  }
  const reason = await readFile(`${file}.failed`, "utf8").catch(() => undefined);
  throw reason === undefined
    ? unavailable(`circus ${name} is not installed yet`, "Circus installs it in the background after its start. Try again in some minutes")
    : unavailable(`circus ${name} is not here: ${reason}`, "Circus tries the install again by itself, also after its next start");
}

function unavailable(message: string, hint: string) {
  return Object.assign(new Error(message), { kind: "unavailable", hint });
}
