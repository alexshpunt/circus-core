// Answers what the agent host asks when it looks for the records that help with a message. The host has the records and
// the rights, and here are the models: a local one for the meaning, and the decision model that the user chose.
import { fileURLToPath } from "node:url";

import { type Asked, judge, measured } from "./judge.ts";
import { type Installed, createLocalFiles } from "./local-files.ts";

type Listed = { id: string; name: string; by: string; model: string; isReady: boolean; keyPage?: string };
type Task = Parameters<Parameters<typeof judge>[0]>[0];
type LineProcess = { ask<Result>(question: object, signal?: AbortSignal): Promise<Result> };
type Answer = (params: any, signal: AbortSignal) => unknown;
export type Needs = {
  answer(question: string, run: Answer): void;
  createLineProcess(script: string, options: { args: string[] }): LineProcess;
  decisions: {
    list(): Promise<Listed[]>;
    setKey(service: string, key?: string): Promise<void>;
    decide(model: string, task: Task, signal: AbortSignal): Promise<Record<string, number>>;
  };
};

const LOCAL_MODEL = fileURLToPath(new URL("./local-model.mjs", import.meta.url));
const SAMPLE: Asked = {
  message: "When does the shop open?",
  reply: "",
  records: [{ id: "sample", summary: "The shop opens at nine" }],
};

export function addRecall({ answer, createLineProcess, decisions }: Needs) {
  const files = createLocalFiles();
  let local: LineProcess | undefined;
  const startLocal = ({ engine, model }: Installed) => createLineProcess(LOCAL_MODEL, { args: [engine, model] });

  async function pick(model: string, asked: Asked, signal: AbortSignal) {
    // The host has only the ID, and the limit belongs to the model.
    const limit = measured(model) ?? measured((await decisions.list()).find(({ id }) => id === model)?.model ?? "");
    if (!limit) throw new Error(`${model} is no decision model that the memory can use`);
    return judge((task, signal) => decisions.decide(model, task, signal), limit, asked, signal);
  }

  answer("prepare", () => files.install().then(() => undefined));
  answer("meanings", async (texts, signal) => {
    const installed = await files.install();
    local ??= startLocal(installed);
    return local.ask(texts, signal);
  });
  answer("judge", async ({ model, ...asked }, signal) => ({ records: await pick(model, asked, signal) }));
  answer("try", ({ model }, signal) => pick(model, SAMPLE, signal).then(() => undefined));
  answer("models", async () => {
    const known = (await decisions.list()).filter(({ model }) => measured(model));
    return { models: known, local: files.progress() };
  });
  answer("key", ({ service, key }) => decisions.setKey(service, key ?? undefined));
}
