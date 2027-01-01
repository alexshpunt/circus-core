// The data of the last release survives the update to a built core and the way back. check.mjs calls it.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { copyFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { Stand, until } from "./stand.mjs";
import { Window } from "./window.mjs";

const OLD_MESSAGES = Number(process.env.OLD_MESSAGES ?? 20_000);
let stand;
let former;
let candidate;
let window;
let pi;

async function step(name, run) {
  const start = Date.now();
  await run();
  console.log(`ok  ${name} (${Date.now() - start} ms)`);
}

/** The path of the database that has this table. */
function databaseWith(table) {
  const files = readdirSync(stand.home, { recursive: true }).filter((name) => /\.(sqlite|db)$/.test(name));
  return files.map((name) => join(stand.home, name)).find((path) => {
    const database = new DatabaseSync(path, { readOnly: true });
    try {
      return database.prepare("SELECT 1 FROM sqlite_master WHERE name = ?").get(table);
    } finally {
      database.close();
    }
  });
}

/** Runs a command as the agent of the chat, to its end. */
async function asAgent(command) {
  const mark = `end-${Math.random().toString(36).slice(2)}`;
  await window.prompt(pi, `run: ${command}; echo ${mark}`);
  // The chat shows it in the prompt too.
  await until(`end of ${command}`, async () => (await window.conversation(pi)).split(mark).length > 2);
}

const search = async (word) => JSON.parse(await window.text("POST", "/history/search", { words: [word] })).count;

async function open() {
  window = await Window.open(stand);
  await window.resume(pi);
}

async function everythingIsThere() {
  const clowns = await window.get("/clowns");
  assert.deepEqual(clowns.filter(({ name }) => name === "Pierrot").map(({ color, agent }) => [color, agent]), [["#aa3355", "pi"]]);
  const { records, catalogs } = await window.get("/memory");
  assert.ok(records.some(({ name, summary }) => name === "Orders" && summary === "Orders leave on Tuesdays"), JSON.stringify(records));
  assert.ok(catalogs.some(({ name }) => name === "shop"));
  assert.match(JSON.stringify(await window.get("/tasks")), /Paint the wagon/);
  assert.match(await window.conversation(pi), /Hello from the old core/);
  assert.equal((await window.get("/list")).rows.some(({ id }) => id === "chat-old"), true);
  assert.ok((await search("zebra-in-the-ring")) >= 1);
}

const stop = async () => {
  window.close();
  const pid = stand.corePid();
  stand.hc("server", "stop");
  await stand.endOf(pid);
};

async function check() {
  await step("the last release makes data", async () => {
    stand.installRelease();
    copyFileSync(stand.hcPath, former);
    window = await Window.open(stand);
    pi = await window.start("pi", stand.folder("work/pi"));
    await window.prompt(pi, "Hello from the old core, zebra-in-the-ring");
    await until("answer", async () => (await window.conversation(pi)).includes("Read: Hello from the old core"));
    const identity = JSON.stringify(["", "pi", pi.session]);
    const changes = [
      { op: "add", id: "circus-1", kind: "project", parent: null, fields: { name: "Shop" }, identity: JSON.stringify(["", pi.folder]) },
      ...Array.from({ length: 200 }, (_, number) => ({
        op: "add", id: `chat-many-${number}`, kind: "chat", parent: "circus-1", fields: { name: `Chat ${number}` },
        identity: JSON.stringify(["", "pi", `old-${number}`]),
      })),
      { op: "add", id: "chat-old", kind: "chat", parent: "circus-1", fields: { name: "Old chat" }, identity },
    ];
    const id = randomUUID();
    await window.text("POST", "/list/changes", { id, name: "check", changes });
    await window.text("POST", "/clowns", { name: "Pierrot", task: "Count the tickets", agent: "pi", color: "#aa3355" });
    await asAgent("circus memory add Orders --catalog shop --about 'What the shop does' --summary 'Orders leave on Tuesdays'");
    await asAgent("circus tasks new 'Paint the wagon' --priority low --reason 'It can wait'");
    await everythingIsThere();
  });

  await step(`a history of ${OLD_MESSAGES} old messages`, async () => {
    await stop();
    const database = new DatabaseSync(databaseWith("items"));
    const [item] = database.prepare("SELECT * FROM items WHERE key GLOB 'messageId/*' LIMIT 1").all();
    const names = Object.keys(item);
    const add = database.prepare(`INSERT INTO items (${names.join()}) VALUES (${names.map(() => "?").join()})`);
    database.exec("BEGIN");
    for (let number = 0; number < OLD_MESSAGES; number += 1) {
      const words = Array.from({ length: 60 }, (_, place) => ((number * 7919 + place * 104729) % 1000003).toString(36)).join(" ");
      const id = `old-${number}`;
      const update = JSON.parse(item.item);
      update.messageId = id;
      update.content = [{ type: "text", text: `${words} ${number === 77 ? "walrus-on-a-ball" : ""}` }];
      const row = { ...item, session: `old-${number % 200}`, key: `messageId/${id}`, item: JSON.stringify(update) };
      if ("position" in row) row.position = number + 10;
      add.run(...names.map((name) => row[name]));
    }
    database.exec("COMMIT");
    database.close();
    await open();
    assert.equal((await search("walrus-on-a-ball")), 1);
  });

  await step("the update with a running chat", async () => {
    window.close();
    const next = stand.run(candidate, ["--version"]).trim();
    // A branch can be older than the last release.
    stand.hc("update", "--from", candidate, "--force");
    assert.equal(stand.version(), next);
    await open();
  });
  await step("all data is there while the index is made", async () => {
    await everythingIsThere();
    assert.equal((await search("walrus-on-a-ball")), 1);
    await window.prompt(pi, "Hello during the index");
    await until("answer", async () => (await window.conversation(pi)).includes("Read: Hello during the index"));
  });
  await step("the index is complete", async () => {
    const path = databaseWith("searchable");
    for (;;) {
      const database = new DatabaseSync(path, { readOnly: true });
      const { waiting } = database.prepare("SELECT count(*) AS waiting FROM searchable WHERE NOT is_indexed").get();
      database.close();
      if (waiting < 5) break;
      await new Promise((done) => setTimeout(done, 1000));
    }
    await everythingIsThere();
    assert.equal((await search("walrus-on-a-ball")), 1);
  });
  await step("new data in the new core", async () => {
    await window.text("PUT", "/clowns/built-in/guide", { name: "Ringmaster", task: "Help", agent: "pi", color: "#112233" });
    await asAgent("circus memory add Colors --catalog shop --summary 'The wagon is red'");
    await asAgent("circus tasks new 'Feed the lion' --priority low --reason 'It can wait'");
    assert.equal((await window.get("/clowns")).length, 2);
  });

  await step("the way back to the last release", async () => {
    await stop();
    stand.replaceCore(former);
    await open();
    await everythingIsThere();
    assert.match(JSON.stringify(await window.get("/memory")), /The wagon is red/);
    assert.match(JSON.stringify(await window.get("/tasks")), /Feed the lion/);
    assert.match(await window.conversation(pi), /Hello during the index/);
    await window.prompt(pi, "Hello after the way back, giraffe-in-a-hat");
    await until("answer", async () => (await window.conversation(pi)).includes("Read: Hello after the way back"));
    await asAgent("circus tasks new 'Sweep the ring' --priority low --reason 'It can wait'");
    assert.ok((await search("giraffe-in-a-hat")) >= 1);
  });
  await step("the new core once more", async () => {
    await stop();
    stand.replaceCore(candidate);
    await open();
    // Nothing ran, so the core moved to its own names.
    assert.match(stand.hcPath, /circus-core$/);
    assert.match(stand.stateFolder, /circus-core/);
    assert.deepEqual(stand.commands(), ["circus"]);
    await everythingIsThere();
    assert.match(JSON.stringify(await window.get("/tasks")), /Sweep the ring/);
    assert.ok((await search("giraffe-in-a-hat")) >= 1);
    assert.equal((await window.get("/clowns")).length, 2);
  });
}

export async function checkData(program) {
  candidate = program;
  stand = new Stand();
  former = join(stand.home, "former-core");
  try {
    await check();
  } catch (error) {
    throw new Error(`The data of the last release: ${error.stack}\n${stand.logs()}`);
  } finally {
    window?.close();
    stand.remove();
  }
}
