// The list of MCP servers with the real codemode and without an agent: CODEMODE=<path of the program> node crates/agent-host/scenarios/mcp.mjs
import { existsSync } from "node:fs";
import { chmod, mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, relative, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { equal } from "./checks.mjs";
import { installCodemode } from "./codemode.mjs";
import { Host } from "./host.mjs";
import { LoginServer } from "./mcp-server.mjs";

const KEY = "secret-of-the-test-4711";
const command = `node ${fileURLToPath(new URL("mcp-server.mjs", import.meta.url))}`;
const state = await mkdtemp(join(tmpdir(), "agent-host-"));
const home = join(state, "home");
const agents = join(state, "agents");
await mkdir(home);
if (process.env.CODEMODE) {
  const program = join(agents, "programs/bin/codemode");
  await mkdir(join(program, ".."), { recursive: true });
  await writeFile(program, `#!/bin/sh\nexec node "${resolve(process.env.CODEMODE)}" "$@"\n`);
  await chmod(program, 0o755);
} else await installCodemode(agents);

const host = new Host();
const web = await new LoginServer().start();
const all = async () => (await host.json("GET", "/mcp")).servers;
const find = async (id) => (await all()).find((server) => server.id === id);
const add = async (name, address, secrets = "") => (await host.json("POST", "/mcp", { name, address, note: "", secrets })).id;
const act = (id, what) => host.json("POST", `/mcp/${id}${what}`, {});

/** Waits for the state, and for the page of a login. */
async function become(id, wanted) {
  let server;
  for (let i = 0; i < 300; i++) {
    server = await find(id);
    if (server.state === wanted && (wanted !== "waiting" || server.url)) return server;
    await sleep(100);
  }
  throw new Error(`${server.name} is ${server.state} and not ${wanted}: ${server.reason}`);
}
/** The user in the browser. */
async function logIn(id) {
  await act(id, "/login");
  const { url } = await become(id, "waiting");
  const page = await fetch(url);
  equal(page.status, 200);
  return become(id, "ready");
}
async function filesWith(folder, words) {
  const found = [];
  for (const entry of await readdir(folder, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const path = join(entry.parentPath, entry.name);
    const content = await readFile(path, "latin1");
    if (words.some((word) => content.includes(word))) found.push(relative(folder, path));
  }
  return found.sort();
}

try {
  await host.start(state, { HOME: home, HC_NO_PROGRAMS: "1" });

  const local = await add("local", command, `KEY=${KEY}`);
  const { tools } = await become(local, "ready");
  equal(tools.map(({ name, changes }) => `${name} ${changes}`).join(), "find-page false,delete-page true");
  console.log("ok a server that is a command");

  const broken = await add("broken", command, `BROKEN=1\nKEY=${KEY}`);
  const { reason } = await become(broken, "failed");
  console.log(`ok a server that fails: ${reason.replaceAll(KEY, "<THE SECRET>")}`);
  equal(reason.includes(KEY), false);

  const remote = await add("remote", `${web.address}/mcp`);
  await become(remote, "login");
  await act(remote, "/login");
  await become(remote, "waiting");
  await act(remote, "/cancel");
  await become(remote, "login");
  equal((await logIn(remote)).login, true);
  console.log("ok a login, after one that the user stopped");

  const before = web.logins;
  await host.restart();
  // The page of the settings asks for this when it opens.
  await host.json("POST", "/mcp/check", {});
  equal((await become(remote, "ready")).login, true);
  await become(local, "ready");
  equal(web.logins, before);
  console.log("ok the login stays after a restart");

  await act(remote, "/remove");
  equal(await find(remote), undefined);
  await act(remote, "/restore");
  equal((await become(remote, "ready")).login, true);
  console.log("ok a removal and its undo keep the login");

  const secrets = await filesWith(state, [KEY, ...web.tokens]);
  equal(secrets.join(), `agents/mcp/logins/${remote}.json,agents/mcp/servers.json`);
  console.log("ok secrets are only in the list and in the login");

  await act(remote, "/logout");
  await become(remote, "login");
  equal(existsSync(join(agents, `mcp/logins/${remote}.json`)), false);
  equal(web.reused, 0);
  console.log("ok a logout deletes the login");
} finally {
  web.close();
  await host.close();
  await rm(state, { recursive: true, force: true });
}
