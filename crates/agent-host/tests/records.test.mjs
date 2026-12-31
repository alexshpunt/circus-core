// Pi and OpenCode ask the host for the records after each tool. tests/extensions.rs runs this.
import assert from "node:assert/strict";
import { copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { laterRecords } from "../src/extensions/circus-records.js";

/** A host that answers with this. */
async function start(t, answer) {
  const folder = mkdtempSync(join(tmpdir(), "circus-records-"));
  mkdirSync(folder, { recursive: true });
  const socket = process.platform === "win32" ? `\\\\.\\pipe\\circus-records-${process.pid}-${Date.now()}` : join(folder, "s");
  const file = join(folder, "circus-host.json");
  writeFileSync(file, JSON.stringify({ socket, route: "/memory/later" }));
  const server = answer && createServer(answer);
  if (server) await new Promise((resolve) => server.listen(socket, resolve));
  t.after(() => {
    server?.closeAllConnections();
    server?.close();
    rmSync(folder, { recursive: true, force: true });
  });
  return pathToFileURL(file);
}

test("the text of the host comes for this session", async (t) => {
  const host = await start(t, async (request, response) => {
    let body = "";
    for await (const part of request) body += part;
    response.end(JSON.stringify({ text: `${request.method} ${request.url} ${body}` }));
  });
  assert.equal(await laterRecords("pi", "s1", host), 'POST /memory/later {"agent":"pi","session":"s1"}');
});

test("a host that is silent, gone or wrong changes nothing and does not hold the tool", async (t) => {
  const refuses = (request, response) => {
    response.statusCode = 500;
    response.end('{"text":"wrong"}');
  };
  const cases = { silent: () => {}, gone: undefined, refuses, strange: (request, response) => response.end("no JSON"), empty: (request, response) => response.end('{"text":null}') };
  for (const [name, answer] of Object.entries(cases)) {
    const host = await start(t, answer);
    const begin = Date.now();
    assert.equal(await laterRecords("pi", "s1", host), undefined, name);
    assert.ok(Date.now() - begin < 1000, name);
  }
});

test("Pi gives the records to the agent and not to a tool that made the call", async (t) => {
  const host = await start(t, (request, response) => response.end('{"text":"The records"}'));
  const names = ["bridge.js", "circus-context.js", "circus-limits.js", "circus-records.js"];
  for (const name of names) copyFileSync(new URL(`../src/extensions/${name}`, import.meta.url), new URL(name, host));
  writeFileSync(new URL("package.json", host), '{"type":"module"}');
  const { default: bridge } = await import(new URL("bridge.js", host));
  const listeners = new Map();
  bridge({ registerCommand() {}, on: (name, listener) => listeners.set(name, listener), events: { emit() {}, on() {} }, appendEntry() {} });
  const told = (event) => listeners.get("tool_result")(event, { sessionManager: { getSessionId: () => "s1" } });
  const content = [{ type: "text", text: "ready" }];
  assert.deepEqual(await told({ content }), { content: [...content, { type: "text", text: "The records" }] });
  assert.equal(await told({ content, parentToolCallId: "t1" }), undefined);
});
