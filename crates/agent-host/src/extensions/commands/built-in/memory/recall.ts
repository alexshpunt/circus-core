// Answers what the agent host asks when it looks for the records that help with a message. The host has the records and
// the rights, and here are the models: a local one for the meaning, and the decision model that the user chose.
import { homedir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { readJson, writeJson } from "../../json-files.mjs";
import { type Asked, type Measured, judge, measured } from "./judge.ts";
import { type Installed, createLocalFiles } from "./local-files.ts";
import { measure } from "./measure.ts";

type Draft = { id?: string; name: string; about: string; address: string; protocol: string; model: string; key?: string | null };
type Listed = { id: string; name: string; by: string; model: string; isReady: boolean; keyPage?: string; own?: object };
type Task = Parameters<Parameters<typeof judge>[0]>[0];
type LineProcess = { ask<Result>(question: object, signal?: AbortSignal): Promise<Result> };
type Answer = (params: any, signal: AbortSignal) => unknown;
export type Needs = {
  answer(question: string, run: Answer): void;
  createLineProcess(script: string, options: { args: string[] }): LineProcess;
  decisions: {
    list(): Promise<Listed[]>;
    modelOf(id: string): Promise<string>;
    wake(id: string): Promise<void>;
    setKey(service: string, key?: string): Promise<void>;
    saveOwn(draft: Draft): Promise<string>;
    removeOwn(id: string): Promise<void>;
    decide(model: string, task: Task, signal: AbortSignal): Promise<Record<string, number>>;
  };
};

const LOCAL_MODEL = fileURLToPath(new URL("./local-model.mjs", import.meta.url));
const SAMPLE: Asked = {
  message: "When does the shop open?",
  reply: "",
  records: [{ id: "sample", summary: "The shop opens at nine" }],
};

/** The limits that measure.ts found, by the ID and the name of the model. So another model behind the same ID has none. */
const limits = {
  file: () => join(homedir(), ".circus", "memory-limits.json"),
  read: (): Promise<Record<string, Measured>> => readJson(limits.file(), {}),
  async keep(name: string, limit: Measured | undefined) {
    const { [name]: _, ...others } = await limits.read();
    await writeJson(limits.file(), limit ? { ...others, [name]: limit } : others);
  },
};

export function addRecall({ answer, createLineProcess, decisions }: Needs) {
  const files = createLocalFiles();
  let local: LineProcess | undefined;
  const startLocal = ({ engine, model }: Installed) => createLineProcess(LOCAL_MODEL, { args: [engine, model] });

  const decideWith = (model: string) => (task: Task, signal: AbortSignal) => decisions.decide(model, task, signal);
  const nameOf = async (model: string) => `${model} ${await decisions.modelOf(model)}`;
  const limitOf = async (model: string) => measured(await decisions.modelOf(model)) ?? (await limits.read())[await nameOf(model)];

  async function pick(model: string, asked: Asked, signal: AbortSignal) {
    const limit = await limitOf(model);
    if (!limit) throw new Error(`the limit of ${model} is not known: choose it again in Settings → Memory`);
    return judge(decideWith(model), limit, asked, signal);
  }
  /** The user chooses the model. The first time, this takes some seconds or, with a slow server, minutes. */
  async function prove(model: string, signal: AbortSignal) {
    if (await limitOf(model)) await pick(model, SAMPLE, signal);
    else await limits.keep(await nameOf(model), await measure(decideWith(model), signal));
  }

  answer("prepare", () => files.install().then(() => undefined));
  async function meanings(texts: object, signal: AbortSignal) {
    const installed = await files.install();
    local ??= startLocal(installed);
    return local.ask(texts, signal);
  }
  answer("meanings", meanings);
  // The user begins to write. The host does not know the text yet, so each model gets a question without a use.
  answer("wake", async ({ model, isLocal }, signal) => {
    await Promise.all([model && decisions.wake(model), isLocal && meanings({ texts: ["a"], isMessage: true }, signal)]);
  });
  answer("judge", async ({ model, ...asked }, signal) => ({ records: await pick(model, asked, signal) }));
  answer("try", ({ model }, signal) => prove(model, signal));
  answer("models", async () => ({ models: await decisions.list(), local: files.progress() }));
  answer("save", async (draft) => {
    const id = await decisions.saveOwn(draft);
    // Another server can have another model with the same name.
    await limits.keep(await nameOf(id), undefined);
    return { id };
  });
  answer("remove", async ({ id }) => {
    await limits.keep(await nameOf(id), undefined);
    await decisions.removeOwn(id);
  });
  answer("key", ({ service, key }) => decisions.setKey(service, key ?? undefined));
}
