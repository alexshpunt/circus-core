// What the scenarios with MCP servers do in the settings, and what they look for after it.
import { readdir, readFile } from "node:fs/promises";
import { join, relative } from "node:path";
import { equal, pause } from "./checks.mjs";

export class McpList {
  constructor(host) {
    this.host = host;
  }

  async find(id) {
    return (await this.host.json("GET", "/mcp")).servers.find((server) => server.id === id);
  }

  async add(name, address, secrets = "") {
    return (await this.host.json("POST", "/mcp", { name, address, note: "", secrets })).id;
  }

  change(id, change) {
    return this.host.json("POST", `/mcp/${id}`, change);
  }

  act(id, what) {
    return this.host.json("POST", `/mcp/${id}/${what}`, {});
  }

  /** Waits for the state, and for the page of a login. */
  async become(id, wanted) {
    let server;
    for (let i = 0; i < 300; i++) {
      server = await this.find(id);
      if (server.state === wanted && (wanted !== "waiting" || server.url)) return server;
      await pause(0.1);
    }
    throw new Error(`${server.name} is ${server.state} and not ${wanted}: ${server.reason}`);
  }

  /** The user in the browser. */
  async logIn(id) {
    await this.act(id, "login");
    const { url } = await this.become(id, "waiting");
    equal((await fetch(url)).status, 200);
    return this.become(id, "ready");
  }
}

/** The files with one of the words, as paths in the folder. */
export async function filesWith(folder, words) {
  const found = [];
  for (const entry of await readdir(folder, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const path = join(entry.parentPath, entry.name);
    // The host can delete a login while this looks.
    const content = await readFile(path, "latin1").catch((error) => {
      if (error.code === "ENOENT") return "";
      throw error;
    });
    if (words.some((word) => content.includes(word))) found.push(relative(folder, path));
  }
  return found.sort();
}
