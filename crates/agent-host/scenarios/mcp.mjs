// The list of MCP servers with the real codemode and without an agent: CODEMODE=<path of the program> node crates/agent-host/scenarios/mcp.mjs
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { equal, until } from "./checks.mjs";
import { putCodemode } from "./codemode.mjs";
import { Host } from "./host.mjs";
import { filesWith, McpList } from "./mcp-list.mjs";
import { LoginServer } from "./mcp-server.mjs";

const KEY = "secret-of-the-test-4711";
const command = `node ${fileURLToPath(new URL("mcp-server.mjs", import.meta.url))}`;
const state = await mkdtemp(join(tmpdir(), "agent-host-"));
const home = join(state, "home");
const agents = join(state, "agents");
await mkdir(home);
await putCodemode(agents);

const host = new Host();
const web = await new LoginServer().start();
const list = new McpList(host);

try {
  await host.start(state, { HOME: home, HC_NO_PROGRAMS: "1" });

  const local = await list.add("local", command, `KEY=${KEY}`);
  const { tools } = await list.become(local, "ready");
  equal(tools.map(({ name, changes }) => `${name} ${changes}`).join(), "find-page false,delete-page true");
  console.log("ok a server that is a command");

  const broken = await list.add("broken", command, `BROKEN=1\nKEY=${KEY}`);
  const { reason } = await list.become(broken, "failed");
  console.log(`ok a server that fails: ${reason.replaceAll(KEY, "<THE SECRET>")}`);
  equal(reason.includes(KEY), false);

  const remote = await list.add("remote", `${web.address}/mcp`);
  await list.become(remote, "login");
  await list.act(remote, "login");
  await list.become(remote, "waiting");
  await list.act(remote, "cancel");
  await list.become(remote, "login");
  equal((await list.logIn(remote)).login, true);
  console.log("ok a login, after one that the user stopped");

  const before = web.logins;
  await host.restart();
  // The page of the settings asks for this when it opens.
  await host.json("POST", "/mcp/check", {});
  equal((await list.become(remote, "ready")).login, true);
  await list.become(local, "ready");
  equal(web.logins, before);
  console.log("ok the login stays after a restart");

  await list.act(remote, "remove");
  equal(await list.find(remote), undefined);
  await list.act(remote, "restore");
  equal((await list.become(remote, "ready")).login, true);
  console.log("ok a removal and its undo keep the login");

  const secrets = await filesWith(state, [KEY, ...web.tokens]);
  equal(secrets.join(), `agents/mcp/logins/${remote}.json,agents/mcp/servers.json`);
  console.log("ok secrets are only in the list and in the login");

  await list.act(remote, "logout");
  await list.become(remote, "login");
  equal(existsSync(join(agents, `mcp/logins/${remote}.json`)), false);
  equal(web.reused, 0);
  console.log("ok a logout deletes the login");

  // The login of a removed server stays for the undo. The next host deletes it, or this one after some time.
  await list.logIn(remote);
  await list.act(remote, "remove");
  await host.restart();
  await until("without the login of a removed server", async () => !(await filesWith(agents, web.tokens)).length, 20);
  console.log("ok a removed server loses its login");
} finally {
  web.close();
  await host.close();
  await rm(state, { recursive: true, force: true });
}
