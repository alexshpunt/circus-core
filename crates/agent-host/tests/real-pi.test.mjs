// The report about the context against the request that a real Pi sends. The model is a local server with fixed answers.
// Run: CIRCUS_TEST_PI=<folder with node_modules/.bin/pi> node --test tests/real-pi.test.mjs
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { delimiter, dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { json } from "node:stream/consumers";
import test from "node:test";
import { fileURLToPath } from "node:url";

const { CIRCUS_TEST_PI } = process.env;
const BRIDGE = fileURLToPath(new URL("../src/extensions/bridge.js", import.meta.url));

/** Another extension of the user. It loads after the bridge, as each extension of a user does. */
const EXTENSION = `
export default function (pi) {
  const tool = { parameters: { type: 'object', properties: {} }, execute: async () => ({ content: [] }) };
  pi.registerTool({ ...tool, name: 'secret_tool', label: 'Secret', description: 'Only for scripts' });
  pi.registerTool({ ...tool, name: 'scripts', label: 'Scripts', description: 'Runs scripts',
    prepareLoadout: () => ({ hiddenDeclarations: ['secret_tool'] }) });
  pi.on('before_agent_start', ({ systemPrompt }) => ({
    systemPrompt: systemPrompt.replace('\\n</rules>', '\\n- Be short.\\n</rules>') + '\\n\\nStay kind.',
  }));
  pi.on('context', ({ messages }) => {
    if (!messages.some(({ content }) => JSON.stringify(content).includes('Second'))) return;
    const [first, answer, ...rest] = messages;
    const short = { ...first, content: [{ type: 'text', text: 'Shortened' }] };
    const thinking = { ...answer, content: answer.content.filter(({ type }) => type !== 'text') };
    return { messages: [short, thinking, ...rest, { role: 'custom', customType: 'weather', content: 'Rain', display: false, timestamp: Date.now() }] };
  });
}`;

/** Speaks the protocol of OpenAI with hidden thinking. */
async function startModel(requests) {
  const server = createServer(async (request, response) => {
    requests.push(await json(request));
    const thought = { type: "reasoning", id: `rs_${requests.length}`, summary: [], encrypted_content: "hidden" };
    const message = { type: "message", id: `msg_${requests.length}`, role: "assistant", status: "completed", content: [{ type: "output_text", text: `Answer ${requests.length}`, annotations: [] }] };
    const usage = { input_tokens: 20_000, output_tokens: 710, total_tokens: 20_710, output_tokens_details: { reasoning_tokens: 700 } };
    const events = [{ type: "response.created", response: { id: "r1" } }];
    for (const [output_index, item] of [thought, message].entries()) {
      events.push({ type: "response.output_item.added", output_index, item }, { type: "response.output_item.done", output_index, item });
    }
    events.push({ type: "response.completed", response: { id: "r1", status: "completed", output: [thought, message], usage } });
    response.writeHead(200, { "content-type": "text/event-stream" });
    response.end(events.map((event) => `event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`).join(""));
  }).listen(0, "127.0.0.1");
  await once(server, "listening");
  return server;
}

test("the report has what a real Pi sends", { skip: !CIRCUS_TEST_PI && "CIRCUS_TEST_PI names no Pi", timeout: 60_000 }, async () => {
  const home = mkdtempSync(join(tmpdir(), "circus-real-pi-")), settings = join(home, ".pi/agent"), requests = [];
  const model = await startModel(requests);
  mkdirSync(settings, { recursive: true });
  const provider = {
    baseUrl: `http://127.0.0.1:${model.address().port}/v1`, api: "openai-responses", apiKey: "none",
    models: [{ id: "scripted", reasoning: true, contextWindow: 100_000 }],
  };
  writeFileSync(join(settings, "models.json"), JSON.stringify({ providers: { check: provider } }));
  writeFileSync(join(settings, "settings.json"), JSON.stringify({ defaultProvider: "check", defaultModel: "scripted" }));
  mkdirSync(join(settings, "extensions"));
  writeFileSync(join(settings, "extensions/other.js"), EXTENSION);
  writeFileSync(join(home, "AGENTS.md"), "Use tabs.");
  const pi = spawn(join(CIRCUS_TEST_PI, "node_modules/.bin/pi"), ["--mode", "rpc", "--extension", BRIDGE], {
    cwd: home,
    env: { HOME: home, PATH: dirname(process.execPath) + delimiter + process.env.PATH, PI_OFFLINE: "1" },
    stdio: ["pipe", "pipe", "inherit"],
  });
  const seen = [];
  const wake = new Set();
  createInterface({ input: pi.stdout }).on("line", (line) => {
    seen.push(JSON.parse(line));
    for (const look of wake) look();
  });
  const wait = (isIt) => new Promise((done) => {
    const look = () => {
      const index = seen.findIndex(isIt);
      if (index === -1) return;
      wake.delete(look);
      done(seen.splice(0, index + 1).at(-1));
    };
    wake.add(look);
    look();
  });
  let id = 0;
  const ask = async (message) => {
    const own = String(++id);
    pi.stdin.write(`${JSON.stringify({ id: own, type: "prompt", message })}\n`);
    const answer = await wait((line) => line.type === "response" && line.id === own);
    assert.ok(answer.success, JSON.stringify(answer));
  };
  const talk = async (message) => {
    await ask(message);
    await wait(({ type }) => type === "agent_settled");
  };
  const report = async () => {
    const path = join(home, `report-${++id}.json`);
    await ask(`/circus-context ${JSON.stringify({ path })}`);
    const { parts, ...total } = JSON.parse(readFileSync(path, "utf8"));
    return { ...total, items: parts.flatMap(({ kind, items }) => items.map((item) => ({ kind, ...item }))) };
  };
  try {
    assert.deepEqual((await report()).items.filter(({ requestOnly }) => requestOnly), [], "before the first request");
    await talk("First message");
    const first = await report();
    const [rules, ...others] = first.items.filter(({ requestOnly }) => requestOnly);
    assert.deepEqual([rules.name, rules.requestOnly], ["rules", "changed"]);
    assert.match(rules.text, /^<rules>\n[^]*\n- Be short\.\n<\/rules>$/);
    assert.deepEqual(others.map(({ name, text }) => [name, text]), [["An extension", "Stay kind."]]);

    await talk("Second message");
    const { items, used } = await report(), request = requests.at(-1), sent = JSON.stringify(request);
    assert.deepEqual(items.filter(({ kind }) => kind === "tools").map(({ name }) => name).toSorted(), request.tools.map(({ name }) => name).toSorted());
    assert.ok(!sent.includes("secret_tool") && request.tools.some(({ name }) => name === "scripts"));
    const marks = items.filter(({ requestOnly }) => requestOnly).map(({ name, text, requestOnly }) => [name, text, requestOnly]);
    assert.deepEqual(marks, [
      ["rules", rules.text, "changed"],
      ["An extension", "Stay kind.", "added"],
      ["user", "Shortened", "changed"],
      ["assistant", "Answer 1", "removed"],
      ["weather", "Rain", "added"],
    ]);
    // The last answer came after the request.
    for (const { kind, text, requestOnly } of items) {
      if (kind === "tools" || text === "Answer 2") continue;
      // The files and the skills are items of their own, so the text around them has a gap.
      const isSent = text.split("\n").every((line) => sent.includes(JSON.stringify(line).slice(1, -1)));
      assert.equal(isSent, requestOnly !== "removed", text);
    }
    const thoughts = items.filter(({ role }) => role === "thinking").map(({ text, tokens }) => [text, tokens]);
    assert.deepEqual(thoughts, [["", 700], ["", 700]]);
    assert.equal(items.reduce((sum, { tokens }) => sum + tokens, 0), used);
  } finally {
    pi.stdin.end();
    const end = once(pi, "exit");
    pi.kill();
    await end;
    model.close();
    rmSync(home, { recursive: true, force: true });
  }
});
