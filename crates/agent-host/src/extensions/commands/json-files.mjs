// The small files that an extension keeps for the user, such as its settings.
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { dirname } from "node:path";

/**
 * An error with a kind and a hint for the caller, as the API of Circus Core has them.
 * @param {string} kind
 * @param {string} message
 */
export const refusal = (kind, message, hint = "") => Object.assign(new Error(message), { kind, hint });

/**
 * The object in the file, on top of `first`. Without the file, only `first`.
 * @param {string} path
 * @param {object} first
 * @returns {Promise<any>}
 */
export async function readJson(path, first) {
  let text;
  try {
    text = await readFile(path, "utf8");
  } catch (error) {
    if (error.code === "ENOENT") return first;
    throw error;
  }
  try {
    return { ...first, ...JSON.parse(text) };
  } catch (error) {
    throw refusal("bad_settings", `${path} is not valid JSON: ${error.message}`, "correct the file");
  }
}

/**
 * Nobody reads half a file, also after a crash. Only the user can read it.
 * @param {string} path
 * @param {object} value
 */
export async function writeJson(path, value) {
  await mkdir(dirname(path), { recursive: true });
  const draft = `${path}.${process.pid}`;
  await writeFile(draft, `${JSON.stringify(value, null, 2)}\n`, { mode: 0o600 });
  await rename(draft, path);
}
