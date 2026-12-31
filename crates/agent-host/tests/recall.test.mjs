// The parts of the memory that run in Node.js and find the records for a message. tests/agent_memory.rs runs this.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const COMMANDS = new URL("../src/extensions/commands/", import.meta.url);
const { judge, measured } = await import(new URL("built-in/memory/judge.ts", COMMANDS));
const { createLocalFiles, TAR } = await import(new URL("built-in/memory/local-files.ts", COMMANDS));
const { decisions } = await import(new URL("decisions.mjs", COMMANDS));
const { createLineProcess } = await import(new URL("line-process.mjs", COMMANDS));
const OF_PI = fileURLToPath(new URL("decisions-of-pi.mjs", COMMANDS));
const LOCAL_MODEL = fileURLToPath(new URL("built-in/memory/local-model.mjs", COMMANDS));

const never = new AbortController().signal;
const QUESTION = { instructions: "Does it help?", criteria: { true: "It helps", false: "It does not" } };

function makeFolder(t) {
  const folder = mkdtempSync(join(tmpdir(), "circus-recall-"));
  t.after(() => rmSync(folder, { recursive: true, force: true }));
  return folder;
}

/** Twenty records. The number in the summary is the probability that the model gives. */
const records = Array.from({ length: 20 }, (_, at) => ({ id: `m${at}`, summary: String(at / 20) }));
const readScores = async ({ state, questions }) =>
  Object.fromEntries(Object.keys(questions).map((name) => [name, Number(state.candidates[name])]));

test("the records above the limit of the model come, the best first", async () => {
  const asked = { message: "Hello", reply: "", records };
  assert.deepEqual(await judge(readScores, { limit: 0.85, orders: 1 }, asked, never), ["m19", "m18", "m17"]);
  assert.deepEqual(await judge(readScores, { limit: 0.85, orders: 3 }, asked, never), ["m19", "m18", "m17"]);
  assert.deepEqual(await judge(readScores, { limit: 0.5, orders: 1 }, { ...asked, records: [] }, never), []);
});

test("a record that is judged several times has the mean of its scores", async () => {
  let count = 0;
  const decide = async ({ questions }) => {
    const score = [1, 0.4][count++];
    return Object.fromEntries(Object.keys(questions).map((name) => [name, score]));
  };
  const one = { message: "Hello", reply: "", records: records.slice(0, 1) };
  assert.deepEqual(await judge(decide, { limit: 0.75, orders: 2 }, one, never), []);
  count = 0;
  assert.deepEqual(await judge(decide, { limit: 0.65, orders: 2 }, one, never), ["m0"]);
});

test("each request has the same number of records, also when the memory has only a few", async () => {
  for (const count of [1, 7, 8, 9]) {
    const sizes = new Set();
    const decide = async ({ questions }) => {
      sizes.add(Object.keys(questions).length);
      return Object.fromEntries(Object.keys(questions).map((name) => [name, 1]));
    };
    const few = records.slice(0, count);
    const found = await judge(decide, { limit: 0.5, orders: 1 }, { message: "Hello", reply: "", records: few }, never);
    assert.deepEqual([...sizes], [8]);
    assert.deepEqual(found.sort(), few.map(({ id }) => id).sort());
  }
});

test("a record that the model refuses to judge does not come, and the others do", async () => {
  const decide = async (task) => {
    const scores = await readScores(task);
    return Object.fromEntries(Object.entries(scores).filter(([, score]) => score !== 0.9));
  };
  const asked = { message: "Hello", reply: "", records };
  assert.deepEqual(await judge(decide, { limit: 0.85, orders: 1 }, asked, never), ["m19", "m17"]);
});

test("a request that fails ends the others", async () => {
  const signals = [];
  const decide = (_, signal) => {
    signals.push(signal);
    if (signals.length === 1) return Promise.reject(new Error("down"));
    return new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason)));
  };
  await assert.rejects(judge(decide, { limit: 0.5, orders: 1 }, { message: "Hello", reply: "", records }, never), /down/);
  assert.ok(signals.length > 1 && signals.every(({ aborted }) => aborted));
});

test("only a model with a measured limit has one", () => {
  assert.ok(measured("jev-latest") && measured("jev-1.14.0") && measured("typesafe/jev-1.14"));
  assert.ok(measured(decisions.modelOf("typesafe")) && measured(decisions.modelOf("openrouter")));
  assert.ok(measured(decisions.modelOf("pi:typesafe/jev-latest")));
  assert.equal(measured("jev-1.16"), undefined);
  assert.equal(measured("somebody/new-model"), undefined);
});

/** Resolves when a part of the model is on the disk. */
async function partOfModelIn(folder) {
  const hasPart = () =>
    readdirSync(folder, { recursive: true }).some((name) => name.endsWith(".gguf.part") && statSync(join(folder, name)).size);
  while (!hasPart()) await new Promise((resolve) => setTimeout(resolve, 10));
}

/** A server with the model and the engine. With `dropWhen`, it drops the first connection in the middle of the model after this resolves. */
async function serveFiles(t, { dropWhen, wrong = false } = {}) {
  const folder = makeFolder(t);
  const name = process.platform === "win32" ? "llama-server.exe" : "llama-server";
  mkdirSync(join(folder, "build"));
  writeFileSync(join(folder, "build", name), "engine");
  execFileSync(TAR, ["-cf", join(folder, "engine.tar"), "-C", folder, "build"]);
  const contents = { "/engine.tar": readFileSync(join(folder, "engine.tar")), "/model": Buffer.alloc(200_000, "model") };
  const starts = [];
  const server = createServer(({ url, headers }, response) => {
    const content = contents[url];
    const start = Number(/^bytes=(\d+)-$/.exec(headers.range ?? "")?.[1] ?? 0);
    if (url === "/model") starts.push(start);
    const rest = wrong && url === "/model" ? Buffer.alloc(content.length, "other") : content.subarray(start);
    response.writeHead(start ? 206 : 200, { "content-length": rest.length });
    if (!dropWhen || url !== "/model" || starts.length > 1) return response.end(rest);
    response.write(rest.subarray(0, 100_000));
    dropWhen().then(() => response.destroy());
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());
  const describe = (path) => ({
    url: `http://127.0.0.1:${server.address().port}${path}`,
    sha256: createHash("sha256").update(contents[path]).digest("hex"),
    bytes: contents[path].length,
  });
  return { files: { model: describe("/model"), engine: describe("/engine.tar") }, model: contents["/model"], starts };
}

test("a download that stops goes on where it stopped, and the files come only once", async (t) => {
  const folder = makeFolder(t);
  const { files, model, starts } = await serveFiles(t, { dropWhen: () => partOfModelIn(folder) });
  const local = createLocalFiles(files, folder);
  assert.equal(local.progress().state, "missing");
  await assert.rejects(local.install());
  assert.equal(local.progress().state, "failed");

  const [installed] = await Promise.all([local.install(), local.install()]);
  assert.equal(local.progress().state, "ready");
  assert.deepEqual(readFileSync(installed.model), model);
  assert.equal(readFileSync(installed.engine, "utf8"), "engine");
  assert.equal(starts.length, 2);
  assert.ok(starts[1] > 0, "the second request asks only for the rest");

  assert.deepEqual(await createLocalFiles(files, folder).install(), installed, "after a new start of the core");
  assert.equal(starts.length, 2);
});

test("a file with another hash does not stay, and the next try loads it from the beginning", async (t) => {
  const { files, starts } = await serveFiles(t, { wrong: true });
  const local = createLocalFiles(files, makeFolder(t));
  await assert.rejects(local.install());
  assert.equal(local.progress().state, "failed");
  await assert.rejects(local.install());
  assert.deepEqual(starts, [0, 0]);
});

/** As llama-server, it refuses a text with too many tokens and half a letter. Here each byte is a token. */
const FAKE_ENGINE = `#!/usr/bin/env node
  const { createServer } = require("node:http");
  createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    if (!body) return response.end();
    const { input } = JSON.parse(body);
    const isGood = input.every((text) => text.isWellFormed() && Buffer.byteLength(text) <= 2048);
    response.writeHead(isGood ? 200 : 400);
    response.end(JSON.stringify({ data: input.map((_, index) => ({ index, embedding: [index] })) }));
  }).listen(process.argv[process.argv.indexOf("--port") + 1], "127.0.0.1");`;

const noShebang = process.platform === "win32" && "Windows starts no script by its first line";
test("the local model takes each text", { skip: noShebang }, async (t) => {
  const engine = join(makeFolder(t), "llama-server");
  writeFileSync(engine, FAKE_ENGINE, { mode: 0o755 });
  const local = createLineProcess(LOCAL_MODEL, { args: [engine, "model"] });
  t.after(() => local.end());
  const texts = ["Tea", "\ua015".repeat(1200), `a${"😀".repeat(1000)}`];
  for (const isMessage of [true, false]) {
    assert.deepEqual(await local.ask({ texts, isMessage }), { vectors: [[0], [1], [2]] });
  }
});

/** A Pi whose decision model refuses each question with the name `secret`, and never answers a slow one. */
const FAKE_PI = `
  export const ModelRuntime = {
    create: async () => ({
      getAvailableOfType: async (type) => [{ provider: "acme", id: "judge-1", name: "Judge", type }],
      classify: async (_, { state, questions }, { signal }) => {
        if (state.slow) await new Promise((_, reject) => signal.addEventListener("abort", () => reject(new Error("stopped"))));
        console.log("a library that prints");
        if (questions.secret) return { stopReason: "error", errorMessage: "The model refused to answer secret" };
        const answers = Object.keys(questions).map((name) => [name, { type: "bool", probability: 0.8 }]);
        return { stopReason: "stop", answers: Object.fromEntries(answers) };
      },
    }),
  };`;

/** The small file starts faster. A Pi without it has only the whole package. */
const FILES_OF_PI = {
  "the small file": { "dist/core/model-runtime.js": FAKE_PI, "dist/index.js": 'throw new Error("the whole Pi is slow")' },
  "the whole package": { "dist/index.js": FAKE_PI },
};

for (const [name, files] of Object.entries(FILES_OF_PI)) test(`the decision models of the installed Pi answer with its login, through ${name}`, async (t) => {
  const folder = makeFolder(t);
  mkdirSync(join(folder, "dist/core"), { recursive: true });
  writeFileSync(join(folder, "package.json"), '{ "type": "module" }');
  for (const [file, text] of Object.entries(files)) writeFileSync(join(folder, file), text);
  writeFileSync(join(folder, "cli.js"), "");
  writeFileSync(join(folder, "pi"), "");
  writeFileSync(join(folder, "pi.cmd"), '"%~dp0\\cli.js" %*');
  const path = process.env.PATH;
  process.env.PATH = folder + delimiter + path;
  t.after(() => (process.env.PATH = path));
  const pi = createLineProcess(OF_PI);
  t.after(() => pi.end());

  assert.deepEqual(await pi.ask({ list: true }), [{ provider: "acme", id: "judge-1", name: "Judge" }]);
  const task = { model: "acme/judge-1", state: {}, questions: { tea: QUESTION, secret: QUESTION } };
  assert.deepEqual(await pi.ask(task), { tea: 0.8 });
  await assert.rejects(pi.ask({ ...task, model: "acme/other" }), ({ kind }) => kind === "not_ready");

  const stop = new AbortController();
  const slow = pi.ask({ ...task, state: { slow: true } }, stop.signal);
  stop.abort(new Error("the user stopped it"));
  await assert.rejects(slow, /the user stopped it/);
  assert.deepEqual(await pi.ask(task), { tea: 0.8 }, "it goes on after a stop");
});

test("a key that does not work does not replace the one that is there", async (t) => {
  const folder = makeFolder(t);
  mkdirSync(join(folder, ".circus"));
  writeFileSync(join(folder, ".circus/decisions-keys.json"), '{ "typesafe": { "plain": "good" } }');
  const { HOME, USERPROFILE } = process.env;
  Object.assign(process.env, { HOME: folder, USERPROFILE: folder });
  t.after(() => {
    for (const [name, value] of Object.entries({ HOME, USERPROFILE })) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
  });
  t.mock.method(globalThis, "fetch", async (_, { headers, body }) => {
    if (headers.authorization !== "Bearer good") return new Response("", { status: 401 });
    const names = Object.keys(JSON.parse(body).questions);
    return Response.json({ answers: Object.fromEntries(names.map((name) => [name, { noul: 0.7 }])) });
  });

  await assert.rejects(decisions.setKey("typesafe", "wrong"), ({ kind }) => kind === "service_failed");
  assert.deepEqual(await decisions.decide("typesafe", { state: {}, questions: { tea: QUESTION } }), { tea: 0.7 });
});

test("a process rests after a time without a question and starts again with the next one", async (t) => {
  const script = join(makeFolder(t), "pid.mjs");
  const lines = new URL("line-process.mjs", COMMANDS).href;
  writeFileSync(script, `import { answerLines } from "${lines}"; answerLines(async ({ dies }) => dies ? process.exit(3) : process.pid);`);
  const child = createLineProcess(script, { restMs: 300 });
  t.after(() => child.end());
  const first = await child.ask({});
  assert.equal(await child.ask({}), first);
  const isGone = () => {
    try {
      return !process.kill(first, 0);
    } catch {
      return true;
    }
  };
  const until = Date.now() + 10_000;
  while (!isGone() && Date.now() < until) await new Promise((resolve) => setTimeout(resolve, 50));
  assert.ok(isGone());
  assert.notEqual(await child.ask({}), first);
  await assert.rejects(child.ask({ dies: true }));
  assert.ok(await child.ask({}));
});
