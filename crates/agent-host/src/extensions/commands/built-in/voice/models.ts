// The models that run on this computer, with transcribe.cpp. Both come from the network when the user asks for a model.
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdir, open, rename, rm, stat, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

import { refusal } from "../../json-files.mjs";
import { clean } from "./services.ts";

const FOLDER = join(process.env.XDG_DATA_HOME || join(homedir(), ".local", "share"), "circus", "voice");
const ENGINE = "transcribe-cpp@0.6.0";
const ENGINE_FOLDER = join(FOLDER, "engine-0.6.0");
const WORKER = join(dirname(fileURLToPath(import.meta.url)), "local.mjs");
/** A download that wrote nothing for so long is over. */
const STILL_MS = 60_000;
/** The slowest model needs less than the length of the recording on an old processor. */
const START_MS = 120_000;
const SPEED = 3;

const run = promisify(execFile);
const page = (name: string, version: string, file: string) =>
  `https://huggingface.co/handy-computer/${name}-gguf/resolve/${version}/${file}`;

export const MODELS = [
  {
    id: "gigaam-v4",
    name: "GigaAM v4",
    about: "Russian and English. The fewest mistakes in Russian, and the fastest here.",
    bytes: 255_076_352,
    sha256: "debd6179b9948beba5c60c0944285e577f732610dd50dee1233884e4b46e3e29",
    url: page("gigaam-v4-e2e-rnnt", "442d9ac7b0e71f6db48ad8021600a51bf48509c8", "gigaam-v4-e2e-rnnt-Q8_0.gguf"),
  },
  {
    id: "parakeet-v3",
    name: "Parakeet v3",
    about: "25 European languages, also Russian.",
    bytes: 739_508_576,
    sha256: "5859f77944efcd8eafa23a6350731960b2b55b2203df51f319665c807d802cc7",
    url: page("parakeet-tdt-0.6b-v3", "d8d8c32cb2017c57e5307767343e97870f8a7f53", "parakeet-tdt-0.6b-v3-Q8_0.gguf"),
  },
  {
    id: "whisper-turbo",
    name: "Whisper large v3 turbo",
    about: "99 languages. Slow without a graphics card.",
    bytes: 886_381_728,
    sha256: "257aa7ec9121c22c167d5e2c49e3e76b4ba0e6e27ebc13074eba0a80f8190220",
    url: page("whisper-large-v3-turbo", "18ada752005f5fddef499256f9a458d0b37a203a", "whisper-large-v3-turbo-Q8_0.gguf"),
  },
];

const fileOf = (id: string) => join(FOLDER, `${id}.gguf`);
const partOf = (id: string) => `${fileOf(id)}.part`;
const factsOf = (path: string) => stat(path).catch(() => undefined);
const megabytes = (bytes: number) => Math.round(bytes / 1e6);

function find(id: string) {
  const model = MODELS.find((model) => model.id === id);
  if (model) return model;
  throw refusal("not_found", `there is no model ${id}`, `choose one of ${MODELS.map(({ id }) => id).join(", ")}`);
}

/** The files tell everything, so another process of the host knows a download too. */
export const list = () =>
  Promise.all(
    MODELS.map(async ({ id, name, about, bytes }) => {
      const [file, part] = await Promise.all([factsOf(fileOf(id)), factsOf(partOf(id))]);
      const isLoading = !file && part && Date.now() - part.mtimeMs < STILL_MS;
      return {
        id,
        name,
        about,
        megabytes: megabytes(bytes),
        isReady: Boolean(file),
        ...(isLoading && { loaded: megabytes(part.size) }),
      };
    }),
  );

async function installEngine() {
  if (await factsOf(join(ENGINE_FOLDER, "node_modules", "transcribe-cpp"))) return;
  const draft = `${ENGINE_FOLDER}.${process.pid}`;
  await rm(draft, { recursive: true, force: true });
  await mkdir(draft, { recursive: true });
  try {
    await writeFile(join(draft, "package.json"), '{ "private": true }\n');
    // The scripts of a package are code that nobody here needs: the libraries come ready.
    const wanted = ["install", "--no-audit", "--no-fund", "--ignore-scripts", "--save-exact", ENGINE];
    await run("npm", wanted, { cwd: draft, timeout: 10 * 60_000 });
    await rename(draft, ENGINE_FOLDER);
  } catch (error: any) {
    await rm(draft, { recursive: true, force: true });
    if (await factsOf(ENGINE_FOLDER)) return;
    console.error(error);
    throw refusal("download_failed", "The program for the models could not be installed.", "look at agents.log");
  }
}

/** Ends when the model is ready. `cancel` takes the file away, and that ends the download. */
export async function download(id: string) {
  const model = find(id);
  if (await factsOf(fileOf(id))) return;
  if ((await list()).find((model) => model.id === id)?.loaded !== undefined) {
    throw refusal("busy", `${model.name} is on its way already`);
  }
  await mkdir(FOLDER, { recursive: true });
  const part = partOf(id);
  const file = await open(part, "w");
  try {
    await installEngine();
    const answer = await fetch(model.url, { signal: AbortSignal.timeout(60 * 60_000) });
    if (!answer.ok || !answer.body) throw refusal("download_failed", `The server answered ${answer.status}.`);
    const sum = createHash("sha256");
    for await (const bytes of answer.body) {
      if (!(await file.stat()).nlink) return;
      sum.update(bytes);
      await file.write(bytes);
    }
    if (!(await file.stat()).nlink) return;
    if (sum.digest("hex") !== model.sha256) throw refusal("download_failed", "The file came damaged. Try again.");
    await rename(part, fileOf(id));
  } catch (error: any) {
    // After `cancel` another download can own the name.
    if ((await file.stat()).nlink) await rm(part, { force: true });
    if (error.kind) throw error;
    console.error(error);
    throw refusal("download_failed", `The download of ${model.name} stopped. Try again.`);
  } finally {
    await file.close();
  }
}

export async function cancel(id: string) {
  await rm(partOf(find(id).id), { force: true });
}

export async function remove(id: string) {
  await cancel(id);
  await rm(fileOf(id), { force: true });
}

export async function transcribe(id: string, recording: string, seconds: number) {
  const { name } = find(id);
  if (!(await factsOf(fileOf(id)))) {
    throw refusal("not_ready", `${name} is not on this computer`, `run \`hc voice download ${id}\``);
  }
  await installEngine();
  try {
    const { stdout } = await run(process.execPath, [WORKER, ENGINE_FOLDER, fileOf(id), recording], {
      timeout: Math.round(START_MS + seconds * SPEED * 1000),
      maxBuffer: 16 * 1024 * 1024,
    });
    return clean(JSON.parse(stdout.slice(stdout.lastIndexOf('{"text"'))).text);
  } catch (error: any) {
    console.error(error);
    throw refusal("model_failed", `${name} ${error.killed ? "took too long" : "failed"}.`, "look at agents.log");
  }
}
