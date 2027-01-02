// How the services of decision models want a question, and how they answer. Each one tells the probability of a yes.
import { refusal } from "./json-files.mjs";

const MOST_ERROR_LETTERS = 200;

/**
 * @typedef {{ instructions: string, criteria: { true: string, false: string } }} Question
 * @typedef {{ state: object, questions: Record<string, Question> }} Task
 * @typedef {{
 *   path: string,
 *   headers(key: string): Record<string, string>,
 *   body(task: Task): object,
 *   answers(told: any): Record<string, number> | undefined,
 * }} Protocol
 */

const bearer = (key) => ({ authorization: `Bearer ${key}` });
const mapOf = (object, change) => Object.fromEntries(Object.entries(object).map(([name, value]) => [name, change(value)]));
const isMap = (value) => typeof value === "object" && value !== null && !Array.isArray(value);
const noulsOf = (answers) => (isMap(answers) ? mapOf(answers, (answer) => answer?.noul) : undefined);

/** @type {Record<string, Protocol>} */
export const PROTOCOLS = {
  /** The one of Jev. Most services and programs speak it. */
  systemone: {
    path: "systemone",
    headers: bearer,
    body: ({ state, questions }) => ({ state, questions: mapOf(questions, (question) => ({ type: "noul", ...question })) }),
    // Cloudflare puts the answer into an envelope.
    answers: (told) => noulsOf(told?.answers ?? told?.result?.answers),
  },
  openai: {
    path: "decisions",
    headers: bearer,
    body: ({ state, questions }) => ({
      input: JSON.stringify(state),
      // It has no field for the meaning of the answers.
      questions: Object.entries(questions).map(([name, { instructions, criteria }]) => ({
        type: "predicate",
        name,
        instructions: `${instructions}\n\nTrue means: ${criteria.true}\nFalse means: ${criteria.false}`,
      })),
    }),
    answers({ answers } = {}) {
      if (!Array.isArray(answers)) return undefined;
      const given = answers.filter(({ type }) => type !== "refusal");
      return Object.fromEntries(given.map(({ name, probability }) => [name, probability]));
    },
  },
  google: {
    path: "decisions",
    headers: (key) => ({ "x-goog-api-key": key }),
    body: ({ state, questions }) => ({
      input: JSON.stringify(state),
      questions: mapOf(questions, ({ instructions, criteria }) => ({
        type: "noul",
        instructions,
        criteria: { true_description: criteria.true, false_description: criteria.false },
      })),
    }),
    answers: (told) => noulsOf(told?.answers),
  },
};

/**
 * @param {{ by: string, protocol: string, url: string, model: string }} service
 * @param {Task} task
 * @param {string | undefined} key
 * @param {AbortSignal} [signal]
 * @returns {Promise<Record<string, number>>}
 */
export async function askService({ by, protocol, url, model }, task, key, signal) {
  const { headers, body, answers } = PROTOCOLS[protocol];
  let answer;
  try {
    answer = await fetch(url, {
      method: "POST",
      headers: { ...(key && headers(key)), "content-type": "application/json" },
      body: JSON.stringify({ model, ...body(task) }),
      signal,
      // The key must not go to another address.
      redirect: "error",
    });
  } catch (error) {
    signal?.throwIfAborted();
    console.error(error);
    throw refusal("service_failed", `${by} cannot be reached`);
  }
  const text = await answer.text();
  if (!answer.ok) throw failure(`${by} ${reasonOf(answer.status, text, key)}`, answer.status);
  const given = answers(readObject(text));
  if (!given) throw failure(`${by} gave no decision`, answer.status);
  return given;
}

const failure = (message, status) => Object.assign(refusal("service_failed", message), { status });

/** A wrong address often has this answer. A page of a website comes with 200 and has no decision. */
const isNoPlace = ({ status }) => status === 200 || status === 404 || status === 405;
/** Some servers read the address as the name of a model. */
const canBeElsewhere = (error) => isNoPlace(error) || error.status === 400;

/**
 * The address for the requests. The pages of the services tell some of its forms: of the server, of the API or of the
 * request itself.
 * @param {{ by: string, protocol: string, address: string, model: string }} service
 * @param {Task} task
 * @param {string | undefined} key
 */
export async function findAddress({ address, ...service }, task, key) {
  const { path } = PROTOCOLS[service.protocol];
  const base = address.replace(/\/+$/u, "");
  const isWhole = base.endsWith(`/${path}`);
  const failures = [];
  for (const url of isWhole ? [base] : [`${base}/${path}`, `${base}/v1/${path}`, base]) {
    try {
      await askService({ ...service, url }, task, key);
      return url;
    } catch (error) {
      if (!canBeElsewhere(error)) throw error;
      failures.push(error);
    }
  }
  throw failures.find((error) => !isNoPlace(error)) ?? refusal("not_found", `${service.by} has no decision model at this address`);
}

function reasonOf(status, text, key) {
  if (status === 401 || status === 403) return key ? "does not accept the key" : "wants a key";
  if (status === 402) return "has no credit left";
  if (status === 429) return "has reached a limit";
  const { error, detail, message } = readObject(text);
  const told = error?.message ?? error ?? detail ?? message ?? "";
  const reason = (typeof told === "string" ? told : JSON.stringify(told)).replaceAll(key || "\0", "…");
  return `refused the request: ${reason.slice(0, MOST_ERROR_LETTERS) || `status ${status}`}`;
}

/** A service that has trouble can answer with a page. */
function readObject(text) {
  try {
    return JSON.parse(text) ?? {};
  } catch {
    return {};
  }
}
