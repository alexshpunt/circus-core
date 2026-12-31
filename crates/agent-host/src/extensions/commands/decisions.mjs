// The models that do not chat: they answer a question with the probability of a yes. An extension gets them as
// `core.decisions`, so each one uses the same services and the same keys.
import { fileURLToPath } from "node:url";

import { refusal } from "./json-files.mjs";
import { keysOf } from "./keys.mjs";
import { createLineProcess } from "./line-process.mjs";

// A new version of a model gives other numbers for the same question, so a version stands here and not the latest one.
const SERVICES = [
  {
    id: "typesafe",
    name: "Jev",
    by: "TypeSafe",
    url: "https://api.typesafe.ai/v1/systemone",
    model: "jev-1.14.0",
    keyPage: "https://console.typesafe.ai",
  },
  {
    id: "openrouter",
    name: "Jev",
    by: "OpenRouter",
    url: "https://openrouter.ai/api/v1/systemone",
    model: "typesafe/jev-1.14",
    keyPage: "https://openrouter.ai/keys",
  },
];
const OF_PI = "pi:";
const MOST_ERROR_LETTERS = 200;
const PI = fileURLToPath(new URL("./decisions-of-pi.mjs", import.meta.url));

/** Shows whether a key works. */
const SAMPLE = {
  state: { text: "The shop opens at nine" },
  questions: { opens: { instructions: "Does the text tell when the shop opens?", criteria: { true: "It does", false: "It does not" } } },
};

/**
 * @typedef {{ instructions: string, criteria: { true: string, false: string } }} Question
 * @typedef {{ state: object, questions: Record<string, Question> }} Task
 * @typedef {{ id: string, name: string, by: string, model: string, isReady: boolean, keyPage?: string }} Listed
 */

const saved = keysOf("decisions");
// The voice asked for the same keys before this module was there.
const ofVoice = keysOf("voice");
const findKey = async (service) => (await saved.get(service)) ?? (await ofVoice.get(service));
const pi = createLineProcess(PI);

export const decisions = {
  /**
   * The models of the services, and those that the installed Pi has a login for. Without Pi there are only the former.
   * @returns {Promise<Listed[]>}
   */
  async list() {
    const own = SERVICES.map(async ({ id, name, by, model, keyPage }) => {
      const isReady = await findKey(id).then(Boolean, () => false);
      return { id, name, by, model, keyPage, isReady };
    });
    const ofPi = pi.ask({ list: true }).catch((error) => {
      console.error(`Pi tells no decision models: ${error.message}`);
      return [];
    });
    const told = (await ofPi).map(({ provider, id, name }) => {
      return { id: `${OF_PI}${provider}/${id}`, name, by: `Pi, ${provider}`, model: id, isReady: true };
    });
    return [...(await Promise.all(own)), ...told];
  },

  /**
   * The name of the model that a service or Pi gets for this ID. It asks nobody, so Pi does not start for it.
   * @param {string} id
   */
  modelOf(id) {
    return SERVICES.find((service) => service.id === id)?.model ?? id;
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
    if (!SERVICES.some(({ id }) => id === service)) throw refusal("not_found", `${service} takes no key`);
    if (key) await askService(service, SAMPLE, key);
    await saved.set(service, key);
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
      : await askService(id, task, await findKey(id), signal);
    for (const [name, probability] of Object.entries(answers)) {
      if (!(probability >= 0 && probability <= 1)) {
        throw refusal("service_failed", `the decision model gave no probability for ${name}`);
      }
    }
    return answers;
  },
};

async function askService(id, { state, questions }, key, signal) {
  const service = SERVICES.find((service) => service.id === id);
  if (!service) throw refusal("not_found", `there is no decision model ${id}`);
  if (!key) throw refusal("no_key", `there is no key for ${service.by}`);
  const asked = Object.entries(questions).map(([name, question]) => [name, { type: "noul", ...question }]);
  let answer;
  try {
    answer = await fetch(service.url, {
      method: "POST",
      headers: { authorization: `Bearer ${key}`, "content-type": "application/json" },
      body: JSON.stringify({ model: service.model, state, questions: Object.fromEntries(asked) }),
      signal,
      // The key must not go to another address.
      redirect: "error",
    });
  } catch (error) {
    signal?.throwIfAborted();
    console.error(error);
    throw refusal("service_failed", `${service.by} cannot be reached`);
  }
  const text = await answer.text();
  if (!answer.ok) throw refusal("service_failed", `${service.by} ${reasonOf(answer.status, text)}`);
  const { answers = {} } = readObject(text);
  return Object.fromEntries(Object.keys(questions).map((name) => [name, answers[name]?.noul]));
}

function reasonOf(status, text) {
  if (status === 401 || status === 403) return "does not accept the key";
  if (status === 402) return "has no credit left";
  if (status === 429) return "has reached a limit";
  const { error } = readObject(text);
  const reason = String(error?.message ?? error ?? "").slice(0, MOST_ERROR_LETTERS);
  return `refused the request: ${reason || `status ${status}`}`;
}

/** A service that has trouble can answer with a page. */
function readObject(text) {
  try {
    return JSON.parse(text) ?? {};
  } catch {
    return {};
  }
}
