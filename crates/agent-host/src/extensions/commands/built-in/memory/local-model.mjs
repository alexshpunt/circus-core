// Turns texts into vectors with the local model. The engine is llama-server, a program with a web server of its own. This
// process owns it, so that it ends together with the host.
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { createServer } from "node:net";
import { setTimeout as sleep } from "node:timers/promises";

import { answerLines } from "../../line-process.mjs";

const [engine, model] = process.argv.slice(2);
// Measured with 50 messages on a computer with 16 busy cores: a message takes 0.23 s with two threads and with four, and
// 9 of 10 messages take at most 0.7 s with two and 1.1 s with four.
const THREADS = 2;
const TOKENS = 2048;
/** A long text takes a second, and its beginning tells what it is about. */
const MOST_LETTERS = 1200;
/** No text has more tokens than bytes. The rest of the tokens is for the task. */
const MOST_BYTES = 1900;
const START_MS = 30_000;
/** The model is trained with a task before each question. A record has none. */
const TASK = "Instruct: Given a message of a user, retrieve notes that help to answer it\nQuery: ";

const key = randomUUID();
const port = await freePort();
const address = `http://127.0.0.1:${port}`;
const server = spawn(
  engine,
  [
    ...["--model", model, "--embeddings", "--pooling", "last", "--host", "127.0.0.1", "--port", port, "--api-key", key],
    ...["--ctx-size", TOKENS, "--batch-size", TOKENS, "--ubatch-size", TOKENS, "--parallel", 1, "--threads", THREADS],
    ...["--gpu-layers", 0, "--no-webui"],
    // Half of the start: a first load that only looks if the model fits, a run without a text, and the template of a chat.
    ...["--fit", "off", "--no-warmup", "--no-jinja", "--chat-template", "chatml"],
  ].map(String),
  { stdio: ["ignore", "ignore", "pipe"], windowsHide: true },
);
let lastWords = "";
server.stderr.on("data", (text) => (lastWords = (lastWords + text).slice(-500)));
let end;
server.on("error", (error) => (end = error.message));
server.on("exit", (code) => (end ??= `it ended with code ${code}: ${lastWords}`));
process.on("exit", () => server.kill());
for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, () => process.exit(0));

const started = start();
// The first question tells it.
started.catch(() => {});

answerLines(async ({ texts, isMessage }, signal) => {
  await started;
  const input = texts.map((text) => (isMessage ? TASK : "") + startOf(text));
  const answer = await fetch(`${address}/v1/embeddings`, {
    method: "POST",
    headers: { authorization: `Bearer ${key}`, "content-type": "application/json" },
    body: JSON.stringify({ input }),
    signal,
  });
  if (!answer.ok) throw new Error(`the local model refused the text: ${(await answer.text()).slice(0, 200)}`);
  const { data } = await answer.json();
  return { vectors: data.sort((a, b) => a.index - b.index).map(({ embedding }) => embedding) };
});

/** One text that the engine refuses would keep all records behind it out of the search. So half a letter must not stay either. */
function startOf(text) {
  return Buffer.from(text.slice(0, MOST_LETTERS)).subarray(0, MOST_BYTES).toString();
}

async function start() {
  const last = Date.now() + START_MS;
  while (Date.now() < last) {
    if (end) throw new Error(`the local model does not start: ${end}`);
    const health = await fetch(`${address}/health`).catch(() => undefined);
    if (health?.ok) return;
    await sleep(50);
  }
  throw new Error("the local model does not start in time");
}

async function freePort() {
  const probe = createServer().listen(0, "127.0.0.1");
  await new Promise((resolve) => probe.once("listening", resolve));
  const { port } = probe.address();
  await new Promise((resolve) => probe.close(resolve));
  return port;
}
