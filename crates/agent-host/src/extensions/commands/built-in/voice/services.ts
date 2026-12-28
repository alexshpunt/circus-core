// The services that take a recording over the network. OpenAI and an own server have the same interface.
import { refusal } from "../../json-files.mjs";
import { find } from "./keys.ts";
import type { Choice, Settings } from "./settings.ts";
import type { Wav } from "./wav.ts";

const CHECK_MS = 15_000;
/** A service needs less time than the recording has, but a queue there can take a minute. */
const WAIT_MS = 60_000;
const MOST_ERROR_LETTERS = 200;

/** `hour` is the price in dollars for an hour of speech. */
export type Service = {
  id: string;
  name: string;
  about: string;
  keyPage?: string;
  models?: { id: string; name: string; hour: number }[];
};

export const SERVICES: Service[] = [
  {
    id: "openrouter",
    name: "OpenRouter",
    about: "One key for the models of OpenAI, Google, Mistral, ElevenLabs and others.",
    keyPage: "openrouter.ai/keys",
    models: [
      { id: "openai/gpt-transcribe", name: "OpenAI GPT Transcribe", hour: 0.27 },
      { id: "mistralai/voxtral-mini-transcribe-3-1", name: "Mistral Voxtral Mini 3.1", hour: 0.21 },
      { id: "elevenlabs/scribe-v3", name: "ElevenLabs Scribe v3", hour: 0.2 },
      { id: "cohere/transcribe-2", name: "Cohere Transcribe 2", hour: 0.09 },
    ],
  },
  {
    id: "openai",
    name: "OpenAI",
    about: "The key of your OpenAI account. A ChatGPT subscription has no such key.",
    keyPage: "platform.openai.com/api-keys",
    models: [{ id: "gpt-transcribe", name: "GPT Transcribe", hour: 0.27 }],
  },
  { id: "server", name: "Own server", about: "Your gateway or your model on another computer." },
];

const ADDRESSES: Record<string, string> = {
  openrouter: "https://openrouter.ai/api/v1",
  openai: "https://api.openai.com/v1",
};
/** OpenRouter tells its models to everyone, so only this shows whether it takes the key. */
const CHECKS: Record<string, string> = { openrouter: "/key" };

const addressOf = (id: string, choice: Choice) => ADDRESSES[id] ?? choice.address;

async function ask({ id, name }: Service, url: string, key: string | undefined, wait: number, body?: BodyInit) {
  const headers: Record<string, string> = {};
  if (key) headers.authorization = `Bearer ${key}`;
  if (typeof body === "string") headers["content-type"] = "application/json";
  let answer: Response;
  try {
    answer = await fetch(url, {
      method: body ? "POST" : "GET",
      headers,
      body,
      signal: AbortSignal.timeout(Math.round(wait)),
      // The key must not go to another address.
      redirect: "error",
    });
  } catch (error: any) {
    console.error(error);
    const why = error.name === "TimeoutError" ? "did not answer in time" : "cannot be reached";
    throw refusal("service_failed", `${name} ${why}.`);
  }
  if (answer.ok) return answer;
  if (answer.status === 401 || answer.status === 403) {
    throw refusal("service_failed", key ? `${name} does not accept this key.` : `${name} needs a key.`);
  }
  if (answer.status === 402) throw refusal("service_failed", `${name} has no credit left.`);
  if (answer.status === 429) throw refusal("service_failed", `${name} has reached a limit. Look at its account.`);
  if (answer.status === 404 && id === "server") throw refusal("service_failed", `${url} does not exist.`);
  const told = await answer.text().catch(() => "");
  throw refusal("service_failed", `${name} refused the request: ${reasonIn(told) || `status ${answer.status}`}`);
}

function reasonIn(text: string) {
  try {
    const { error } = JSON.parse(text);
    return String(error?.message ?? error ?? "").slice(0, MOST_ERROR_LETTERS);
  } catch {
    return "";
  }
}

/** Costs nothing. */
export async function check(service: Service, choice: Choice, key?: string) {
  const url = `${addressOf(service.id, choice)}${CHECKS[service.id] ?? "/models"}`;
  await ask(service, url, key ?? (await find(service.id, choice)), CHECK_MS);
}

export async function transcribe(service: Service, settings: Settings, wav: Wav, name: string) {
  const choice: Choice = settings[service.id] ?? {};
  const address = addressOf(service.id, choice);
  const model = choice.model ?? service.models?.[0].id;
  if (!address || !model) {
    throw refusal("not_ready", `${service.name} is not set up`, `run \`hc voice connect ${service.id}\``);
  }
  const key = await find(service.id, choice);
  const body = service.id === "openrouter" ? jsonBody(model, settings, wav) : formBody(model, settings, wav, name);
  const answer = await ask(service, `${address}/audio/transcriptions`, key, WAIT_MS + wav.seconds * 1000, body);
  const { text } = (await answer.json().catch(() => ({}))) as { text?: unknown };
  if (typeof text !== "string") throw refusal("service_failed", `${service.name} gave no text.`);
  return clean(text);
}

function formBody(model: string, { languages, words, hint }: Settings, { bytes }: Wav, name: string) {
  const form = new FormData();
  form.set("model", model);
  form.set("file", new Blob([new Uint8Array(bytes)], { type: "audio/wav" }), name);
  // Other models refuse the lists, and take one language and a text.
  if (/(^|\/)gpt-transcribe/.test(model)) {
    for (const language of languages) form.append("languages[]", language);
    for (const word of words) form.append("keywords[]", word);
    if (hint) form.set("prompt", hint);
    return form;
  }
  if (languages.length === 1) form.set("language", languages[0]);
  const prompt = [hint, words.join(", ")].filter(Boolean).join("\n");
  if (prompt) form.set("prompt", prompt);
  return form;
}

const jsonBody = (model: string, { languages }: Settings, { bytes }: Wav) =>
  JSON.stringify({
    model,
    input_audio: { data: bytes.toString("base64"), format: "wav" },
    ...(languages.length === 1 && { language: languages[0] }),
  });

/** A service can answer with characters that move the cursor of a terminal. */
export const clean = (text: string) => text.replace(/[\u0000-\u0009\u000b-\u001f\u007f-\u009f]/g, " ").trim();
