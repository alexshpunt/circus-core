// The file with the choices. People and agents can edit it, and the next recording follows it.
import { homedir } from "node:os";
import { join } from "node:path";

import { readJson, refusal, writeJson } from "../../json-files.mjs";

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
