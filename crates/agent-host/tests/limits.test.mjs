// The bridge in Pi asks the providers for their limits. tests/extensions.rs runs this. The answers have the form of real
// ones, with invented values.
import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, readFileSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import bridge from "../src/extensions/bridge.js";
import { createLimits } from "../src/extensions/circus-limits.js";
import { openCodeLimits } from "../src/providers/opencode-limits.mjs";

const MINUTE = 60_000, NOW = Date.parse("2026-01-07T15:00:00Z");
const RESET = "2026-01-07T18:40:00.000Z", EPOCH = Date.parse(RESET) / 1000;
const TOKEN = `head.${Buffer.from(JSON.stringify({ "https://api.openai.com/auth": { chatgpt_account_id: "account-1" } })).toString("base64url")}.secret-access`;
const SECRETS = ["secret-access", "secret-github", "account-1"];

const PROVIDERS = {
  anthropic: {
    baseUrl: "https://api.anthropic.com", asks: "https://api.anthropic.com/api/oauth/usage",
    answer: { five_hour: { utilization: 34, resets_at: RESET }, seven_day: { utilization: 61.5, resets_at: null }, seven_day_opus: null, seven_day_sonnet: { utilization: 100, resets_at: RESET }, extra_usage: { is_enabled: false } },
    expected: [["plan", "PT5H", 34, RESET, "ok"], ["plan", "P7D", 61.5, undefined, "ok"], ["week-sonnet", "P7D", 100, RESET, "exceeded"]],
  },
  "openai-codex": {
    baseUrl: "https://chatgpt.com/backend-api", asks: "https://chatgpt.com/backend-api/wham/usage",
    answer: {
      email: "ada@example.com", plan_type: "plus",
      rate_limit: { primary_window: { used_percent: 86, limit_window_seconds: 18000, reset_at: EPOCH }, secondary_window: { used_percent: 12, limit_window_seconds: 604800, reset_at: EPOCH } },
      additional_rate_limits: [{ limit_name: "Small model", metered_feature: "small", rate_limit: { primary_window: { used_percent: 5, limit_window_seconds: 2592000 } } }],
    },
    expected: [["plan", "PT5H", 86, RESET, "warning"], ["plan", "P7D", 12, RESET, "ok"], ["model-small-primary", undefined, 5, undefined, "ok"]],
  },
  "github-copilot": {
    baseUrl: "https://api.individual.githubcopilot.com", asks: "https://api.github.com/copilot_internal/user",
    answer: { login: "ada", quota_reset_date_utc: RESET, quota_snapshots: { premium_interactions: { entitlement: 300, quota_remaining: 75, unlimited: false } } },
    expected: [["premium", "P1M", 75, RESET, "ok"]],
  },
  "opencode-go": {
    baseUrl: "https://opencode.ai/zen/go/v1", asks: "https://opencode.ai/zen/go/v1/usage",
    answer: { usage: { rolling: { status: "rate-limited", percent: 99, resetsAt: RESET }, weekly: { status: "ok", percent: 20, resetsAt: RESET }, monthly: { status: "ok", percent: 10, resetsAt: RESET } } },
    expected: [["plan", "PT5H", 99, RESET, "exceeded"], ["plan", "P7D", 20, RESET, "ok"], ["plan", "P1M", 10, RESET, "ok"]],
  },
};

/** A machine with any number of Pi. reply(url): what the provider answers. */
function createMachine(t, reply = (url) => Response.json(Object.values(PROVIDERS).find(({ asks }) => asks === url).answer)) {
  const folder = mkdtempSync(join(tmpdir(), "circus-limits-")), asked = [];
  t.after(() => rmSync(folder, { recursive: true }));
  let now = NOW;
  const stored = { type: "oauth", access: TOKEN, refresh: "secret-github" };
  const createPi = () => createLimits({
    folder: join(folder, "limits"), now: () => now, readStored: async () => stored,
    async fetch(url, options) {
      asked.push({ url, ...options });
      return reply(url, asked.length);
    },
  });
  return { createPi, asked, stored, later: (ms) => { now += ms; }, files: () => readdirSync(join(folder, "limits")).map((name) => join(folder, "limits", name)) };
}
function contextOf(provider, { oauth = true, auth = { apiKey: TOKEN }, ...model } = {}) {
  return {
    model: { provider, baseUrl: PROVIDERS[provider]?.baseUrl, ...model },
    modelRegistry: { isUsingOAuth: () => oauth, getProvider: () => undefined, getProviderAuth: async () => auth && { auth } },
  };
}
const seen = ({ pools }) => pools.flatMap(({ poolId, meters }) => meters.map(({ window, usedPercent, resetsAt, status }) => [poolId, window, usedPercent, resetsAt, status]));

for (const [provider, { asks, expected }] of Object.entries(PROVIDERS)) {
  test(`${provider} tells its limits, and nothing secret stays`, async (t) => {
    const { createPi, asked, files } = createMachine(t);
    const limits = await createPi()(contextOf(provider));
    assert.deepEqual(seen(limits), expected);
    const [{ url, headers, redirect }] = asked;
    assert.deepEqual([asked.length, url, redirect], [1, asks, "error"]);
    assert.equal(headers.authorization, `Bearer ${provider === "github-copilot" ? "secret-github" : TOKEN}`);
    const left = JSON.stringify(limits) + files().map((file) => file + readFileSync(file, "utf8")).join();
    for (const secret of [...SECRETS, "ada"]) assert.ok(!left.includes(secret), secret);
  });
}

test("the token goes only to the official address, and only a subscription has limits", async (t) => {
  const { createPi, asked, stored } = createMachine(t), limitsOf = createPi();
  const refused = [
    contextOf("anthropic", { baseUrl: "https://proxy.example.com" }),
    contextOf("anthropic", { baseUrl: "https://api.anthropic.com.example.com" }),
    contextOf("openai-codex", { auth: { apiKey: TOKEN, baseUrl: "https://proxy.example.com" } }),
    contextOf("openai-codex", { baseUrl: "http://chatgpt.com/backend-api" }),
    contextOf("anthropic", { oauth: false }),
    contextOf("anthropic", { auth: null }),
    contextOf("other", { baseUrl: "https://api.example.com" }),
    {},
  ];
  for (const context of refused) assert.deepEqual((await limitsOf(context)).pools, []);
  stored.enterpriseUrl = "github.example.com";
  assert.deepEqual((await limitsOf(contextOf("github-copilot"))).pools, []);
  assert.equal(asked.length, 0);
});

test("all Pi together ask a provider once in five minutes", async (t) => {
  const { createPi, asked, later } = createMachine(t);
  const all = Array.from({ length: 8 }, createPi), look = () => Promise.all(all.map((limitsOf) => limitsOf(contextOf("anthropic"))));
  for (const limits of await look()) assert.equal(limits.pools.length, 2);
  later(5 * MINUTE - 1);
  await look();
  assert.equal(asked.length, 1);
  await all[0](contextOf("opencode-go"));
  assert.equal(asked.length, 2);
  later(1);
  await look();
  assert.equal(asked.length, 3);
});

test("after a refusal all wait, and the former limits stay", async (t) => {
  const { createPi, asked, later } = createMachine(t, (url, count) => count === 2 ? new Response("", { status: 429, headers: { "retry-after": "0" } })
    : count === 3 ? new Response("", { status: 429, headers: { "retry-after": "3600" } }) : Response.json(PROVIDERS.anthropic.answer));
  const look = async () => (await createPi()(contextOf("anthropic"))).pools.length;
  await look();
  for (const [pause, count] of [[5, 2], [14, 2], [1, 3], [59, 3], [1, 4]]) {
    later(pause * MINUTE);
    assert.deepEqual([await look(), asked.length], [2, count]);
  }
});

test("a provider that does not answer keeps the former limits, and an unknown answer hides them", async (t) => {
  let reply = () => Response.json(PROVIDERS.anthropic.answer);
  const { createPi, later } = createMachine(t, () => reply());
  const look = async () => {
    later(5 * MINUTE);
    return (await createPi()(contextOf("anthropic"))).pools.length;
  };
  assert.equal(await look(), 2);
  reply = () => { throw new TypeError("fetch failed"); };
  assert.equal(await look(), 2);
  reply = () => new Response("", { status: 503 });
  assert.equal(await look(), 2);
  for (const other of [{}, null, [], { five_hour: { utilization: "much" }, limits: [null, 1] }]) {
    reply = () => Response.json(other);
    assert.equal(await look(), 0);
  }
  reply = () => new Response("<html>");
  assert.equal(await look(), 0);
  reply = () => new Response("", { status: 401 });
  assert.equal(await look(), 0);
});

test("a Pi that ended in the middle of its question stops nobody", async (t) => {
  const { createPi, asked, files, later } = createMachine(t);
  await createPi()(contextOf("anthropic"));
  const [file] = files();
  writeFileSync(file, JSON.stringify({ askedAt: NOW - 60_000, until: NOW + 4 * MINUTE, isAsking: true, pools: [] }));
  writeFileSync(`${file}.lock`, "");
  utimesSync(`${file}.lock`, 1, 1);
  assert.deepEqual([(await createPi()(contextOf("anthropic"))).pools, asked.length], [[], 1]);
  later(4 * MINUTE);
  assert.equal((await createPi()(contextOf("anthropic"))).pools.length, 2);
});

test("Pi asks only while the host wants it, and tells the limits of the new model", async () => {
  const commands = new Map(), listeners = new Map(), told = [], looks = [];
  bridge({
    registerCommand: (name, { handler }) => commands.set(name, handler),
    on: (name, listener) => listeners.set(name, listener),
    events: { emit() {}, on() {} },
  }, async ({ model }) => {
    looks.push(model.provider);
    return { provider: model.provider, pools: [] };
  });
  const registry = { isUsingOAuth: () => false }, at = (provider) => ({ model: { provider }, modelRegistry: registry });
  const change = async (provider) => {
    listeners.get("model_select")({ model: { provider } }, { modelRegistry: registry });
    await new Promise(setImmediate);
  };
  const want = (on, provider) => commands.get("circus-limits")(JSON.stringify({ on }), at(provider));
  const ui = { setStatus: (key, text) => key === "circus:limits" && told.push(JSON.parse(text).provider) };
  listeners.get("session_start")({}, { ...at("one"), mode: "rpc", ui });
  await change("two");
  assert.deepEqual(looks, []);
  await want(true, "one");
  await change("two");
  assert.deepEqual(told, ["one", "two"]);
  // The next one comes after the look for the new model.
  listeners.get("turn_end")({}, at("two"));
  assert.equal(looks.length, 2);
  await want(false, "two");
  await change("one");
  assert.deepEqual([looks.length, told.length], [2, 2]);
});

/** OpenCode with one login to the provider, as its database keeps it. id: the name that OpenCode has for it. */
const openCodeProvider = (provider) => provider === "openai-codex" ? "openai" : provider;
const openCodeLogin = (provider, more) => provider === "opencode-go" ? { type: "key", key: TOKEN, ...more }
  : { type: "oauth", access: TOKEN, refresh: "secret-github", expires: provider === "github-copilot" ? 0 : NOW + 60 * MINUTE, ...more };
async function askOpenCode(t, logins) {
  const folder = mkdtempSync(join(tmpdir(), "circus-limits-")), asked = [];
  t.after(() => rmSync(folder, { recursive: true }));
  const told = await openCodeLimits({
    createLimits, folder, database: "opencode.db", now: () => NOW, stored: async () => logins,
    async fetch(url, options) {
      asked.push({ url, ...options });
      return Response.json(Object.values(PROVIDERS).find(({ asks }) => asks === url).answer);
    },
  });
  return { told, asked };
}

for (const [provider, { asks, expected }] of Object.entries(PROVIDERS)) {
  test(`OpenCode tells the limits of ${provider} through its login`, async (t) => {
    const id = openCodeProvider(provider);
    const { told, asked } = await askOpenCode(t, [[id, openCodeLogin(provider)]]);
    assert.deepEqual(seen(told), expected.map(([pool, ...meter]) => [`${id}/${pool}`, ...meter]));
    assert.deepEqual(told.pools.map(({ _meta }) => _meta["app.circus/provider"].id), told.pools.map(() => id));
    assert.deepEqual([asked.length, asked[0].url], [1, asks]);
    for (const secret of SECRETS) assert.ok(!JSON.stringify(told).includes(secret), secret);
  });
}

test("OpenCode keeps the refresh of its logins to itself", async (t) => {
  const { told, asked } = await askOpenCode(t, [
    ["openai", openCodeLogin("openai-codex", { expires: NOW - MINUTE })],
    ["anthropic", { type: "key", key: "secret-access" }],
    ["github-copilot", openCodeLogin("github-copilot", { metadata: { enterpriseUrl: "github.example.com" } })],
    ["deepseek", { type: "key", key: "secret-access" }],
  ]);
  assert.deepEqual([told, asked.length], [{ pools: [] }, 0]);
});

test("OpenCode without a database that can be read has no limits", async () => {
  const told = await openCodeLimits({ createLimits, folder: "unused", database: join(tmpdir(), "circus-no-such-folder", "opencode.db") });
  assert.deepEqual(told, { pools: [] });
});
