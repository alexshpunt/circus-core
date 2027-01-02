// The keys of services that an extension uses. On Windows and in its WSL they are encrypted for the account of the user,
// as Windows does it for the passwords of the user. On another system only the user can read the file.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import { readJson, refusal, writeJson } from "./json-files.mjs";

// A service of the host does not have the folders of Windows in its PATH.
const WINDOWS = process.platform === "win32" ? process.env.SystemRoot : "/mnt/c/Windows";
const POWERSHELL = `${WINDOWS}/System32/WindowsPowerShell/v1.0/powershell.exe`;
const LIMIT_MS = 30_000;
const ENCRYPT =
  "$in = [Console]::In.ReadToEnd().Trim(); ConvertFrom-SecureString (ConvertTo-SecureString $in -AsPlainText -Force)";
const DECRYPT =
  "$in = [Console]::In.ReadToEnd().Trim(); " +
  "[Net.NetworkCredential]::new('', (ConvertTo-SecureString $in)).Password";

function runInWindows(script, input) {
  return new Promise((resolve, reject) => {
    const child = spawn(POWERSHELL, ["-NoProfile", "-NonInteractive", "-Command", script], {
      cwd: WINDOWS,
      timeout: LIMIT_MS,
      windowsHide: true,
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

/**
 * The keys of one extension, by the names of their services. They are in ~/.circus/<extension>-keys.json.
 * @param {string} extension
 */
export function keysOf(extension) {
  const file = () => join(homedir(), ".circus", `${extension}-keys.json`);
  /** The start of PowerShell takes a second, so each key is decrypted once. */
  const known = new Map();

  return {
    /**
     * @param {string} service
     * @returns {Promise<string | undefined>}
     */
    async get(service) {
      const { encrypted, plain } = (await readJson(file(), {}))[service] ?? {};
      if (plain) return plain;
      if (!encrypted) return undefined;
      const key = known.get(encrypted) ?? (await runInWindows(DECRYPT, encrypted));
      known.set(encrypted, key);
      return key;
    },
    /**
     * It decrypts nothing, so it takes no time.
     * @param {string} service
     */
    async has(service) {
      return Object.hasOwn(await readJson(file(), {}), service);
    },
    /**
     * Without a key it forgets the one that is there.
     * @param {string} service
     * @param {string | undefined} key
     */
    async set(service, key) {
      const kept = existsSync(POWERSHELL) ? { encrypted: key && (await runInWindows(ENCRYPT, key)) } : { plain: key };
      const { [service]: _, ...others } = await readJson(file(), {});
      await writeJson(file(), key ? { ...others, [service]: kept } : others);
    },
  };
}
