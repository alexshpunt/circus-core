// Scripts of two real agents use one server with one login. It costs a few short turns of cheap models:
// CODEMODE=<path of the program> node crates/agent-host/scenarios/mcp-agents.mjs [claude codex]
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { agents } from "./agents.mjs";
import { equal } from "./checks.mjs";
import { putCodemode } from "./codemode.mjs";
import { Host } from "./host.mjs";
import { filesWith, McpList } from "./mcp-list.mjs";
import { LoginServer } from "./mcp-server.mjs";
import { Talk } from "./talk.mjs";

const names = process.argv.length > 2 ? process.argv.slice(2) : ["claude", "codex"];
const state = await mkdtemp(join(tmpdir(), "agent-host-"));
const folder = await mkdtemp(join(tmpdir(), "circus-mcp-"));
await putCodemode(join(state, "agents"));
const host = new Host();
const web = await new LoginServer().start();
// Each use must renew the login, and a refresh token works only once.
web.lifetime = 1;
const talks = names.map((name) => new Talk(host, agents[name], folder));
const calls = () => web.calls.splice(0).sort().join();
/** All agents at the same time. */
const turn = (words) =>
  Promise.all(
    talks.map((talk) =>
      talk.turn(
        `Run exactly this script with your codemode tool, one time, and tell me its result or its error in one line: ` +
          `return await tools.pages.find_page({ words: "${words}-${talk.agent}" })`,
      ),
    ),
  );
const expected = (words) => names.map((name) => `${words}-${name}`).sort().join();

let failed = 1;
try {
  await host.start(state, { HC_NO_PROGRAMS: "1" });
  await host.changeSettings({ codemode_agents: names });
  const list = new McpList(host);
  const id = await list.add("pages", `${web.address}/mcp`);
  await list.become(id, "login");
  await list.logIn(id);
  talks[0].answerQuestions();
  await Promise.all(talks.map((talk) => talk.open()));

  await turn("first");
  equal(calls(), expected("first"));
  console.log(`ok ${names.join(" and ")} use one login`);

  await list.change(id, { tool: { name: "find-page", on: false } });
  await turn("off");
  equal(calls(), "");
  await list.change(id, { tool: { name: "find-page", on: true } });
  console.log("ok a tool that is off does not work in a chat that runs");

  await host.restart();
  await Promise.all(talks.map((talk) => talk.resume()));
  await turn("later");
  equal(calls(), expected("later"));
  equal(`${web.logins} login, ${web.reused} reused`, "1 login, 0 reused");
  console.log(`ok the same login after a restart of the host, renewed ${web.renewed} times`);

  equal((await filesWith(join(state, "agents"), web.tokens)).join(), `mcp/logins/${id}.json`);
  equal((await filesWith(folder, web.tokens)).join(), "");
  console.log("ok no token is in the journal, in the history or in a log");
  failed = 0;
} catch (error) {
  console.log(`FAILED ${error.message}`);
  for (const talk of talks) console.log(`${talk.agent}: ${talk.sessionId && talk.lastAnswer(0)}`);
} finally {
  for (const talk of talks) if (talk.sessionId) await talk.call("session/close", { sessionId: talk.sessionId }).catch(() => {});
  await host.close();
  web.close();
  for (const each of [state, folder]) await rm(each, { recursive: true, force: true });
}
process.exit(failed);
