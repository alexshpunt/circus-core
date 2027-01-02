// Brings the local model of the memory and its engine to this machine once. The model finds records by their meaning.
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, createWriteStream } from "node:fs";
import { mkdir, readdir, rename, rm, stat, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import type { ReadableStream } from "node:stream/web";
import { promisify } from "node:util";

export type File = { url: string; sha256: string; bytes: number };
export type Files = { model: File; engine?: File };
export type Installed = { model: string; engine: string };
export type Progress = { state: "missing" | "loading" | "ready" | "failed"; received: number; total: number; reason?: string };

const LLAMA = "https://github.com/ggml-org/llama.cpp/releases/download/b13849/llama-b13849-bin-";
const ENGINES: Record<string, File> = {
  "darwin-arm64": {
    url: `${LLAMA}macos-arm64.tar.gz`,
    sha256: "81251262d9be4205a412143862b05153ebc55dad0ac7e9593fe5a5957c3aab04",
    bytes: 17_993_578,
  },
  "linux-x64": {
    url: `${LLAMA}ubuntu-x64.tar.gz`,
    sha256: "cc294fe6527703937fcf8698149759e12c1ccf59b33eef0dc4420ea9d7d33c6e",
    bytes: 24_919_864,
  },
  "win32-x64": {
    url: `${LLAMA}win-cpu-x64.zip`,
    sha256: "64fbe0a1e24b4ac496964f24cece3fbb56b00acfaf50b40638099c077e4c720a",
    bytes: 27_840_034,
  },
};
/** harrier-oss-v1-270m of Microsoft, MIT license, with 4 bits for each number. */
const MODEL: File = {
  url: "https://github.com/alexshpunt/circus-core/releases/download/memory-model-1/harrier-oss-v1-270m-Q4_K_M.gguf",
  sha256: "db64eb3c194adf9d2e88ca2b859a47534bd2553d30cd8b7488e68bff3798258f",
  bytes: 253_114_048,
};
export const FILES: Files = { model: MODEL, engine: ENGINES[`${process.platform}-${process.arch}`] };
const FOLDER = join(homedir(), ".circus/memory-model");
/** The tar of Windows reads zip files too, and one of Git that comes first in PATH does not. */
export const TAR = process.platform === "win32" ? join(process.env.SystemRoot!, "System32/tar.exe") : "tar";
/** A connection that gives nothing for this time is dead. */
const SILENCE_MS = 60_000;

export function createLocalFiles(files = FILES, folder = FOLDER) {
  const total = files.model.bytes + (files.engine?.bytes ?? 0);
  let progress: Progress = { state: "missing", received: 0, total };
  let running: Promise<Installed> | undefined;

  async function install(): Promise<Installed> {
    if (!files.engine) throw new Error("there is no local model for this kind of computer");
    const received = new Map<File, number>();
    const tell = (file: File, bytes: number) => {
      received.set(file, bytes);
      progress = { state: "loading", received: [...received.values()].reduce((sum, bytes) => sum + bytes, 0), total };
    };
    await mkdir(folder, { recursive: true });
    const model = join(folder, `${files.model.sha256.slice(0, 12)}.gguf`);
    const engine = join(folder, files.engine.sha256.slice(0, 12));
    if (!(await exists(join(engine, "complete")))) {
      const archive = join(folder, files.engine.url.split("/").at(-1)!);
      await download(files.engine, archive, tell);
      await rm(engine, { recursive: true, force: true });
      await mkdir(engine);
      await promisify(execFile)(TAR, ["-xf", archive, "-C", engine]);
      await writeFile(join(engine, "complete"), "");
      await rm(archive);
    }
    if (!(await exists(model))) await download(files.model, model, tell);
    const program = await findProgram(engine);
    progress = { state: "ready", received: total, total };
    return { model, engine: program };
  }

  return {
    progress: () => progress,
    /** All callers share one download. After a failure the next call goes on where it stopped. */
    install() {
      running ??= install().catch((error) => {
        running = undefined;
        progress = { ...progress, state: "failed", reason: error.message };
        throw error;
      });
      return running;
    },
  };
}

const exists = (path: string) => stat(path).then(() => true, () => false);

async function findProgram(engine: string) {
  const name = process.platform === "win32" ? "llama-server.exe" : "llama-server";
  const found = (await readdir(engine, { recursive: true })).find((file) => file.split(/[\\/]/).at(-1) === name);
  if (!found) throw new Error(`the engine has no ${name}`);
  return join(engine, found);
}

/** The file gets its name only when its hash is right. */
async function download(file: File, path: string, tell: (file: File, bytes: number) => void) {
  const part = `${path}.part`;
  let start = await stat(part).then(({ size }) => size, () => 0);
  if (start < file.bytes) {
    const silence = new AbortController();
    const watch = setTimeout(() => silence.abort(new Error("the server went silent")), SILENCE_MS);
    try {
      const headers = start ? { range: `bytes=${start}-` } : undefined;
      const answer = await fetch(file.url, { headers, signal: silence.signal }).catch((error) => {
        throw new Error(`cannot reach ${new URL(file.url).host}: ${error.cause?.message ?? error.message}`);
      });
      if (!answer.ok || !answer.body) throw new Error(`${new URL(file.url).host} answered with status ${answer.status}`);
      if (answer.status !== 206) start = 0;
      let received = start;
      const count = async function* (chunks: AsyncIterable<Uint8Array>) {
        for await (const chunk of chunks) {
          watch.refresh();
          tell(file, (received += chunk.length));
          yield chunk;
        }
      };
      await pipeline(Readable.fromWeb(answer.body as ReadableStream), count, createWriteStream(part, { flags: start ? "a" : "w" }));
    } finally {
      clearTimeout(watch);
    }
  }
  const hash = createHash("sha256");
  await pipeline(createReadStream(part), hash);
  if (hash.digest("hex") !== file.sha256) {
    await rm(part);
    throw new Error(`the file from ${new URL(file.url).host} is not the right one`);
  }
  await rename(part, path);
}
