// The file with the choices. People and agents can edit it, and the next recording follows it.
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

export const NOBODY = "nobody";
export const FILE = join(homedir(), ".circus", "voice.json");

export type Choice = {
  model?: string;
  /** Only for an own server. */
  address?: string;
  /** Where the key is: `saved`, `env:NAME` or `pi`. Never the key itself. */
  key?: string;
};
export type Settings = {
  /** `nobody`, a model or a service. */
  used: string;
  /** Such as `ru`. Helps a service with speech in several languages. */
  languages: string[];
  /** Names and terms that a service would write in another way. */
  words: string[];
  /** Tells a service what the recordings are like. */
  hint: string;
  [service: string]: any;
};

const FIRST: Settings = { used: NOBODY, languages: [], words: [], hint: "" };

/** An error with a kind and a hint for the caller. */
export const refusal = (kind: string, message: string, hint = "") => Object.assign(new Error(message), { kind, hint });

export async function readJson(path: string, first: object) {
  let text: string;
  try {
    text = await readFile(path, "utf8");
  } catch (error: any) {
    if (error.code === "ENOENT") return first;
    throw error;
  }
  try {
    return { ...first, ...JSON.parse(text) };
  } catch (error: any) {
    throw refusal("bad_settings", `${path} is not valid JSON: ${error.message}`, "correct the file");
  }
}

/** Nobody reads half a file, also after a crash. */
export async function writeJson(path: string, value: object) {
  await mkdir(dirname(path), { recursive: true });
  const draft = `${path}.${process.pid}`;
  await writeFile(draft, `${JSON.stringify(value, null, 2)}\n`, { mode: 0o600 });
  await rename(draft, path);
}

export async function read(): Promise<Settings> {
  const settings = await readJson(FILE, FIRST);
  for (const name of ["languages", "words"]) {
    const list = settings[name];
    if (!Array.isArray(list) || !list.every((item) => typeof item === "string")) {
      throw refusal("bad_settings", `${name} in ${FILE} must be a list of texts`, "correct the file");
    }
  }
  return settings;
}

let last: Promise<unknown> = Promise.resolve();

/** One after the other, so that two changes at once both stay. */
export function change(next: (settings: Settings) => Settings) {
  const done = last.then(async () => writeJson(FILE, next(await read())));
  last = done.catch(() => {});
  return done;
}
