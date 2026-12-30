// Clowns: the permanent agents of the user. A clown gives itself an icon here. The agent host keeps the clowns, and it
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
  options: Record<string, never>;
  run(args: Args, context: Context): Promise<{ text: string; json: object }>;
};
type Core = {
  addCommand<Args>(usage: string, command: Command<Args>): void;
  host<Result>(method: string, path: string, body?: object): Promise<Result>;
  ownAgent(context: Context): Promise<string | null>;
};
type Clown = { id: string; name: string };

export default function clowns(core: Core) {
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
