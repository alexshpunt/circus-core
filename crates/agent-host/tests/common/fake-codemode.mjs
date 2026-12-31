#!/usr/bin/env node
// Stands in for codemode: its commands for one MCP server. The address of a server says how it behaves. The files next to
// this script tell what happened, and when the user is ready in the browser.
import { appendFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const [command, what, id] = process.argv.slice(2);
const file = process.env.CODEMODE_MCP_SERVERS;
const folder = import.meta.dirname;
const login = join(dirname(file), "logins", `${id}.json`);
const print = (line) => console.log(JSON.stringify(line));

if (command !== "mcp-servers") {
  // The check before the start of an agent.
  process.exit(command === "check" ? 0 : 2);
}
appendFileSync(join(folder, "asked"), `${what} ${id}\n`);
process.on("SIGTERM", () => {
  appendFileSync(join(folder, "asked"), `end ${what}\n`);
  process.exit(0);
});

const server = JSON.parse(readFileSync(file, "utf8")).servers.find((server) => server.id === id);
const address = server?.url ?? server?.command;

function check() {
  if (address.includes("broken")) {
    console.error("codemode broke");
    process.exit(3);
  }
  if (address.includes("fail")) {
    return print({ state: "failed", reason: `It refused ${Object.values(server.env ?? server.headers).join()}` });
  }
  if (address.includes("login") && !existsSync(login)) return print({ state: "login" });
  const tools = [{ name: "search", description: "Finds pages", changes: false }, { name: "delete-page", changes: true }];
  print({ state: "ready", tools, login: existsSync(login), account: null });
}

if (what === "check") {
  while (existsSync(join(folder, "slow"))) await sleep(20);
  check();
} else if (what === "login") {
  print({ url: "https://login.example.com" });
  while (!existsSync(join(folder, "pressed"))) await sleep(20);
  mkdirSync(dirname(login), { recursive: true });
  writeFileSync(login, "{}");
  check();
} else {
  rmSync(login, { force: true });
}
