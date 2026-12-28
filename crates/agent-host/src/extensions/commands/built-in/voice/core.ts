// Voice messages: who turns a recording into text. The settings page of Circus uses the same commands as people and
// agents. The choice is in ~/.circus/voice.json. The keys are not in it, so an agent can read and change the file.
import { basename, resolve } from "node:path";

import { refusal } from "../../json-files.mjs";
import { saved } from "./keys.ts";
import { MODELS, cancel, download, list, remove, transcribe as transcribeHere } from "./models.ts";
import { check, SERVICES, transcribe as transcribeThere } from "./services.ts";
import type { Service } from "./services.ts";
import { FILE, NOBODY, change, read } from "./settings.ts";
import type { Settings } from "./settings.ts";
import { readWav } from "./wav.ts";

type Context = { folder: string };
type Option = { value?: string; multiple?: boolean; description: string };
type Command<Args> = {
  description: string;
  options?: Record<string, Option>;
  run(args: Args, context: Context): Promise<{ text: string; json: object }>;
};
type Core = { addCommand<Args>(usage: string, command: Command<Args>): void };
type Connection = { service: string; key?: string; "key-from"?: string; model?: string; address?: string };

const IDS = [NOBODY, ...MODELS.map(({ id }) => id), ...SERVICES.map(({ id }) => id)];

const isReady = ({ id }: Service, settings: Settings) =>
  Boolean(settings[id]?.model && (id === "server" ? settings[id].address : settings[id].key));

const service = (id: string) => SERVICES.find((service) => service.id === id);

function known(id: string) {
  if (!IDS.includes(id)) throw refusal("not_found", `there is no ${id}`, `choose one of ${IDS.join(", ")}`);
}

async function state() {
  const [settings, models] = await Promise.all([read(), list()]);
  const services = SERVICES.map((service) => ({
    ...service,
    ...settings[service.id],
    isReady: isReady(service, settings),
  }));
  return { used: settings.used, file: FILE, models, services, settings };
}

async function show() {
  const json = await state();
  const mark = ({ id, isReady }: { id: string; isReady: boolean }) =>
    `  ${id === json.used ? "*" : " "} ${id.padEnd(14)} ${isReady ? "ready" : "not set up"}`;
  const rows = [`  ${json.used === NOBODY ? "*" : " "} ${NOBODY}`, ...[...json.models, ...json.services].map(mark)];
  return { text: `Who makes the text of voice messages:\n${rows.join("\n")}\n\nSettings: ${FILE}`, json };
}

async function use({ source }: { source: string }) {
  known(source);
  const { models, services } = await state();
  if (source !== NOBODY && ![...models, ...services].find(({ id }) => id === source)?.isReady) {
    const command = service(source) ? `connect ${source}` : `download ${source}`;
    throw refusal("not_ready", `${source} is not set up`, `run \`hc voice ${command}\` first`);
  }
  await change((settings) => ({ ...settings, used: source }));
  return show();
}

/** Asks the service whether it takes the key, which costs nothing, and only then keeps it. */
async function connect({ service: id, key, "key-from": from, model, address }: Connection) {
  const wanted = service(id);
  if (!wanted) throw refusal("not_found", `there is no service ${id}`, "choose openrouter, openai or server");
  const old = (await read())[id];
  const next = {
    ...old,
    model: model ?? old?.model ?? wanted.models?.[0].id,
    ...(id === "server" && { address: (address ?? old?.address)?.replace(/\/+$/, "") }),
    key: key ? "saved" : (from ?? old?.key),
  };
  if (!next.model) throw refusal("usage", "the server needs a --model");
  if (id === "server" && !next.address) throw refusal("usage", "the server needs an --address");
  if (id !== "server" && !next.key) throw refusal("usage", `${wanted.name} needs a --key or --key-from`);
  await check(wanted, next, key);
  if (key) await saved.set(id, key);
  await change((settings) => ({ ...settings, [id]: next }));
  return show();
}

async function forget({ source }: { source: string }) {
  known(source);
  if (service(source)) await saved.set(source, undefined);
  else await remove(source);
  await change(({ [source]: _, ...settings }) => ({
    ...settings,
    used: settings.used === source ? NOBODY : settings.used,
  }));
  return show();
}

async function transcribe({ file, source }: { file: string; source?: string }, { folder }: Context) {
  const settings = await read();
  const used = source ?? settings.used;
  known(used);
  if (used === NOBODY) throw refusal("not_ready", "nobody makes the text of voice messages", "see `hc voice show`");
  const wav = await readWav(resolve(folder, file));
  const there = service(used);
  const text = there
    ? await transcribeThere(there, settings, wav, basename(file))
    : await transcribeHere(used, resolve(folder, file), wav.seconds);
  return { text, json: { text, source: used } };
}

export default function (core: Core) {
  core.addCommand("voice show", {
    description: "Show who turns voice messages into text, and the file with these settings",
    run: show,
  });
  core.addCommand("voice use <source>", {
    description: `Choose who does it: ${IDS.join(", ")}`,
    run: use,
  });
  core.addCommand("voice download <model>", {
    description: `Download a model that runs on this computer: ${MODELS.map(({ id }) => id).join(", ")}`,
    async run({ model }: { model: string }) {
      await download(model);
      return show();
    },
  });
  core.addCommand("voice cancel <model>", {
    description: "Stop the download of a model",
    async run({ model }: { model: string }) {
      await cancel(model);
      return show();
    },
  });
  core.addCommand("voice connect <service>", {
    description: "Set up openrouter, openai or your own server, after a check of the key without cost",
    options: {
      key: { value: "KEY", description: "The key. It is kept apart from the settings" },
      "key-from": { value: "PLACE", description: "`env:NAME` for a variable, or `pi` for the key that Pi has" },
      model: { value: "MODEL", description: "The model of the service" },
      address: { value: "URL", description: "Of your own server, such as http://localhost:4000/v1" },
    },
    run: connect,
  });
  core.addCommand("voice forget <source>", {
    description: "Delete a downloaded model, or the key of a service",
    run: forget,
  });
  core.addCommand("voice transcribe <file>", {
    description: "Print the text of a WAV recording. A service gets paid for it",
    options: { source: { value: "SOURCE", description: "Another one than the chosen one" } },
    run: transcribe,
  });
}
