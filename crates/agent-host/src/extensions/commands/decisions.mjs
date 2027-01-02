// The models that do not chat: they answer a question with the probability of a yes. An extension gets them as
// `core.decisions`, so each one uses the same services and the same keys.
import { randomUUID } from "node:crypto";
import { homedir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { PROTOCOLS, askService, findAddress } from "./decision-protocols.mjs";
import { readJson, refusal, writeJson } from "./json-files.mjs";
import { keysOf } from "./keys.mjs";
import { createLineProcess } from "./line-process.mjs";

// A new version of a model gives other numbers for the same question, so a version stands here and not the latest one.
const SERVICES = [
  {
    id: "typesafe",
    name: "Jev",
    by: "TypeSafe",
    protocol: "systemone",
    url: "https://api.typesafe.ai/v1/systemone",
    model: "jev-1.14.0",
    keyPage: "https://console.typesafe.ai",
  },
  {
    id: "openrouter",
    name: "Jev",
    by: "OpenRouter",
    protocol: "systemone",
    url: "https://openrouter.ai/api/v1/systemone",
    model: "typesafe/jev-1.14",
    keyPage: "https://openrouter.ai/keys",
  },
  {
    id: "openai",
    name: "GPT-6 Luna",
    by: "OpenAI",
    protocol: "openai",
    url: "https://api.openai.com/v1/decisions",
    model: "gpt-6-luna",
    keyPage: "https://platform.openai.com/api-keys",
  },
  {
    id: "google",
    name: "Gemini Decision 2",
    by: "Google",
    protocol: "google",
    url: "https://generativelanguage.googleapis.com/v1beta/decisions",
    model: "gemini-decision-2",
    keyPage: "https://aistudio.google.com/apikey",
  },
  {
    id: "perplexity",
    name: "Decider",
    by: "Perplexity",
    protocol: "systemone",
    url: "https://api.perplexity.ai/v1/systemone",
    model: "pplx-decider-v1-27b",
    keyPage: "https://www.perplexity.ai/account/api/keys",
  },
];
const OF_PI = "pi:";
const OF_USER = "own:";
const PI = fileURLToPath(new URL("./decisions-of-pi.mjs", import.meta.url));

/** Shows whether a model answers. */
const SAMPLE = {
  state: { text: "The shop opens at nine" },
  questions: { opens: { instructions: "Does the text tell when the shop opens?", criteria: { true: "It does", false: "It does not" } } },
};

/**
 * @typedef {import("./decision-protocols.mjs").Task} Task
 * @typedef {{ name: string, about: string, address: string, protocol: string, model: string }} Draft What the user tells of a model.
 * @typedef {Draft & { id: string, url: string }} Own
 * @typedef {{
 *   id: string, name: string, by: string, model: string, isReady: boolean, keyPage?: string, own?: Draft & { hasKey: boolean },
 * }} Listed
 */

const saved = keysOf("decisions");
// The voice asked for the same keys before this module was there.
const ofVoice = keysOf("voice");
const findKey = async (service) => (await saved.get(service)) ?? (await ofVoice.get(service));
const pi = createLineProcess(PI);

const fileOfOwn = () => join(homedir(), ".circus", "decision-models.json");
/** @returns {Promise<Own[]>} */
const readOwn = async () => (await readJson(fileOfOwn(), { models: [] })).models;
const hostOf = (address) => new URL(address).host;
const withHost = (own) => ({ ...own, by: hostOf(own.address) });

async function findService(id) {
  const service = SERVICES.find((service) => service.id === id);
  if (service) return service;
  const own = (await readOwn()).find((own) => own.id === id);
  if (!own) throw refusal("not_found", `there is no decision model ${id}`);
  return withHost(own);
}

export const decisions = {
  /**
   * The models of the services, those that the user added, and those that the installed Pi has a login for.
   * @returns {Promise<Listed[]>}
   */
  async list() {
    const ofServices = SERVICES.map(async ({ id, name, by, model, keyPage }) => {
      const isReady = await findKey(id).then(Boolean, () => false);
      return { id, name, by, model, keyPage, isReady };
    });
    const ofUser = (await readOwn()).map(async ({ id, url, ...own }) => {
      const hasKey = await saved.has(id);
      return { id, name: own.name, by: hostOf(own.address), model: own.model, isReady: true, own: { ...own, hasKey } };
    });
    const ofPi = pi.ask({ list: true }).catch((error) => {
      console.error(`Pi tells no decision models: ${error.message}`);
      return [];
    });
    const told = (await ofPi).map(({ provider, id, name }) => {
      return { id: `${OF_PI}${provider}/${id}`, name, by: `Pi, ${provider}`, model: id, isReady: true };
    });
    return [...(await Promise.all([...ofServices, ...ofUser])), ...told];
  },

  /**
   * The name of the model that a service or Pi gets for this ID. It asks nobody, so Pi does not start for it.
   * @param {string} id
   */
  async modelOf(id) {
    return id.startsWith(OF_PI) ? id : (await findService(id)).model;
  },

  /**
   * Starts what the model needs, because Pi takes a moment after a rest. A failure comes with the next question.
   * @param {string} id
   */
  async wake(id) {
    if (id.startsWith(OF_PI)) await pi.ask({ list: true }).catch(() => {});
  },

  /**
   * Saves a key only if it works, so a wrong one does not replace the one that is there. Without a key it forgets that one.
   * @param {string} service
   * @param {string | undefined} key
   */
  async setKey(service, key) {
    const known = SERVICES.find(({ id }) => id === service);
    if (!known) throw refusal("not_found", `${service} takes no key`);
    if (key) await askService(known, SAMPLE, key);
    await saved.set(service, key);
  },

  /**
   * Saves a model of the user only if it answers. A server of the user can work without a key.
   * @param {Draft & { id?: string, key?: string | null }} draft With an ID it changes that model, and without a key that model keeps
   *   its own. `null` takes the key away.
   * @returns {Promise<string>} The ID of the model.
   */
  async saveOwn({ id, key, ...draft }) {
    const own = check(draft);
    const models = await readOwn();
    const at = models.findIndex((own) => own.id === id);
    if (id && at < 0) throw refusal("not_found", `there is no decision model ${id}`);
    const url = await findAddress(withHost(own), SAMPLE, key === undefined && id ? await saved.get(id) : key || undefined);
    const known = { id: id ?? OF_USER + randomUUID().slice(0, 8), ...own, url };
    if (key !== undefined) await saved.set(known.id, key || undefined);
    await writeJson(fileOfOwn(), { models: at < 0 ? [...models, known] : models.with(at, known) });
    return known.id;
  },

  /**
   * Forgets a model of the user and its key.
   * @param {string} id
   */
  async removeOwn(id) {
    const models = await readOwn();
    if (!models.some((own) => own.id === id)) throw refusal("not_found", `there is no decision model ${id}`);
    await writeJson(fileOfOwn(), { models: models.filter((own) => own.id !== id) });
    await saved.set(id, undefined);
  },

  /**
   * The probability of a yes for each question. A question without one is a question that the model refused.
   * @param {string} id
   * @param {Task} task
   * @param {AbortSignal} [signal]
   * @returns {Promise<Record<string, number>>}
   */
  async decide(id, task, signal) {
    const answers = id.startsWith(OF_PI)
      ? await pi.ask({ model: id.slice(OF_PI.length), ...task }, signal)
      : await askWithKey(await findService(id), task, signal);
    for (const [name, probability] of Object.entries(answers)) {
      if (!(probability >= 0 && probability <= 1)) {
        throw refusal("service_failed", `the decision model gave no probability for ${name}`);
      }
    }
    return answers;
  },
};

async function askWithKey(service, task, signal) {
  const key = await findKey(service.id);
  if (!key && service.keyPage) throw refusal("no_key", `there is no key for ${service.by}`);
  return askService(service, task, key, signal);
}

/** @returns {Draft} */
function check({ name, about, address, protocol, model }) {
  const text = (value) => String(value ?? "").trim();
  const own = { name: text(name), about: text(about), address: text(address), protocol, model: text(model) };
  if (!own.name) throw refusal("bad_model", "the model needs a name");
  if (!own.model) throw refusal("bad_model", "tell which model the service must use");
  if (!Object.hasOwn(PROTOCOLS, protocol)) throw refusal("bad_model", `there is no protocol ${protocol}`);
  const url = URL.canParse(own.address) && new URL(own.address);
  if (!url || !/^https?:$/u.test(url.protocol)) throw refusal("bad_model", "the address must begin with https:// or http://");
  // The window shows the address, so it must not have a key.
  if (url.username || url.password || url.search || url.hash) throw refusal("bad_model", "the address must have no key and no question mark");
  return own;
}
