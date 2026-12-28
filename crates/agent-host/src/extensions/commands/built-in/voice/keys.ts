// The keys of the services. On Windows with WSL they are encrypted for the account of the user, as Windows does it for
// the passwords of the user. On another system only the user can read the file.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import { FILE, readJson, refusal, writeJson } from "./settings.ts";
import type { Choice } from "./settings.ts";

const KEYS = join(homedir(), ".circus", "voice-keys.json");
const PI_KEYS = join(homedir(), ".pi", "agent", "auth.json");
// A service of the host does not have the folders of Windows in its PATH.
const POWERSHELL = "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe";
const LIMIT_MS = 30_000;
const ENCRYPT =
  "$in = [Console]::In.ReadToEnd().Trim(); ConvertFrom-SecureString (ConvertTo-SecureString $in -AsPlainText -Force)";
const DECRYPT =
  "$in = [Console]::In.ReadToEnd().Trim(); " +
  "[Net.NetworkCredential]::new('', (ConvertTo-SecureString $in)).Password";

type Kept = { encrypted?: string; plain?: string };

/** The start of PowerShell takes a second, so each key is decrypted once. */
const known = new Map<string, string>();

function runInWindows(script: string, input: string) {
  return new Promise<string>((resolve, reject) => {
    const child = spawn(POWERSHELL, ["-NoProfile", "-NonInteractive", "-Command", script], {
      cwd: "/mnt/c",
      timeout: LIMIT_MS,
      stdio: ["pipe", "pipe", "ignore"],
    });
    let output = "";
    child.stdout.setEncoding("utf8").on("data", (part) => (output += part));
    child.stdin.on("error", () => {});
    child.on("error", reject);
    child.on("close", (code) => {
      if (code === 0 && output.trim()) resolve(output.trim());
      else reject(refusal("key_failed", "Windows cannot encrypt or decrypt the key", "save the key again"));
    });
    child.stdin.end(input);
  });
}

/** Without a key it forgets the one that is there. */
export async function keep(service: string, key: string | undefined) {
  const { [service]: _, ...others } = await readJson(KEYS, {});
  known.delete(service);
  if (key === undefined) return writeJson(KEYS, others);
  const kept: Kept = existsSync(POWERSHELL) ? { encrypted: await runInWindows(ENCRYPT, key) } : { plain: key };
  await writeJson(KEYS, { ...others, [service]: kept });
}

async function readSaved(service: string) {
  const { encrypted, plain }: Kept = (await readJson(KEYS, {}))[service] ?? {};
  if (plain) return plain;
  if (!encrypted) return undefined;
  const id = `${service} ${encrypted}`;
  const key = known.get(id) ?? (await runInWindows(DECRYPT, encrypted));
  known.set(id, key);
  return key;
}

async function readFromPi(service: string) {
  const { type, key } = (await readJson(PI_KEYS, {}))[service] ?? {};
  if (type !== "api_key" || typeof key !== "string" || key.startsWith("!")) return undefined;
  return key.startsWith("$") ? process.env[key.slice(1).replace(/^\{|\}$/g, "")] : key;
}

/** The key at the place that the settings name. An own server can do without one. */
export async function find(service: string, { key: place }: Choice) {
  if (!place) return undefined;
  const name = /^env:(\w+)$/.exec(place)?.[1];
  if (!name && place !== "saved" && place !== "pi") {
    const hint = "write `saved`, `env:NAME` or `pi`. A key itself must not be in this file";
    throw refusal("bad_settings", `the key of ${service} in ${FILE} is no place of a key`, hint);
  }
  const key = name ? process.env[name] : await (place === "pi" ? readFromPi : readSaved)(service);
  if (!key) throw refusal("no_key", `there is no key for ${service}`, `run \`hc voice connect ${service}\``);
  return key;
}
