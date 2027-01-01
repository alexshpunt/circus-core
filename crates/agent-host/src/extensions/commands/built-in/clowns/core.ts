// Clowns: the permanent agents of the user. An agent makes one here, and a clown gives itself an icon. The agent host keeps the clowns, and it
// refuses a new icon while the user chose one.
import { readFile } from "node:fs/promises";
import { extname, resolve } from "node:path";

const TYPES: Record<string, string> = {
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
};

type Context = { folder: string; terminal: string | null };
type Command<Args> = {
  description: string;
  options: Record<string, { value: string; description: string }>;
  run(args: Args, context: Context): Promise<{ text: string; json: object }>;
};
type Core = {
  addCommand<Args>(usage: string, command: Command<Args>): void;
  host<Result>(method: string, path: string, body?: object): Promise<Result>;
  ownAgent(context: Context): Promise<string | null>;
};
type Clown = { id: string; name: string; session: string; works_in: string };
type Wanted = { name: string; task: string; project?: string; agent?: string; model?: string; level?: string };

export default function clowns(core: Core) {
  core.addCommand<Wanted>("clowns new <name> <task>", {
    description:
      "Make a clown that is bound to your project: a permanent agent with a chat, a name and a home of its own. It works in the folder " +
      "of the project and begins with its task at once. Make one only if your user asks for it",
    options: {
      project: { value: "NAME", description: "Another project than yours" },
      agent: { value: "AGENT", description: "Which agent plays it, such as claude (default: yours)" },
      model: { value: "MODEL", description: "Another model than the usual one" },
      level: { value: "LEVEL", description: "Another reasoning level than the usual one" },
    },
    async run(wanted, context) {
      const clown = await core.host<Clown>("POST", "/clowns/new", { terminal: await core.ownAgent(context), ...wanted });
      const { id, name, session, works_in: folder } = clown;
      return { text: `${name} works now in ${folder}. Your user finds it in the sidebar, in the project`, json: { id, name, session, folder } };
    },
  });
  core.addCommand("clowns icon <file>", {
    description:
      "Give yourself an icon, if you are a clown: a square SVG or picture that is clear at 16 pixels. " +
      "An icon that your user chose stays",
    options: {},
    async run({ file }: { file: string }, context) {
      const type = TYPES[extname(file).toLowerCase()];
      if (!type) throw new Error(`An icon is one of these files: ${Object.keys(TYPES).join(", ")}`);
      const content = await readFile(resolve(context.folder, file), "base64");
      const terminal = await core.ownAgent(context);
      const icon = `data:${type};base64,${content}`;
      const { id, name } = await core.host<Clown>("POST", "/clowns/icon", { terminal: terminal ?? "", icon });
      return { text: `${name} has a new icon`, json: { id, name } };
    },
  });
}
