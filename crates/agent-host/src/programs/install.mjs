// Installs one program for the agents: `node install.mjs <folder> <command>`, where the command is the word after `hc`.
// `hc` finds a program in the folder `bin` only after it worked here. A second run continues after a failure.

import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { createWriteStream, existsSync } from "node:fs";
import { chmod, mkdir, open, readdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import path from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { setTimeout } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const MINUTE = 60_000;

/** For a new version, change the address, the checksum and the name of the folder. */
const PROGRAMS = {
  browser: { folder: "agent-browser-0.45.1", install: installBrowser },
  desktop: { folder: "desktop-axi-0.1.3", install: installDesktop },
  github: { folder: "gh-axi-0.2.0", install: installGitHub },
  linear: { folder: "linear-axi-0.4.4", install: installLinear },
  websearch: { folder: "websearch-axi-0.2.1", install: installWebsearch },
};
const FILES = {
  browser: {
    url: "https://github.com/vercel-labs/agent-browser/releases/download/v0.45.1/agent-browser-linux-x64",
    sha256: "02a8212b11c45807eea77cee4dd3cd394f5b7574106d3b7f9d289fc23b934603",
  },
  browserPackage: {
    url: "https://registry.npmjs.org/agent-browser/-/agent-browser-0.45.1.tgz",
    sha256: "a53242fcac9709ea795726da14d622a2dcdd11a7aa7c82749ce16511ce430526",
  },
  desktop: {
    url: "https://github.com/alexshpunt/desktop-axi/releases/download/v0.1.3/hc-desktop.tgz",
    sha256: "32bf7dc20537d6d059e3e53243e5634b87bdb967f00f26aca661b29c1605d22d",
  },
  github: {
    url: "https://github.com/alexshpunt/gh-axi/releases/download/v0.2.0/hc-github.tgz",
    sha256: "e3db332fc8a861ab362198d496a0c81166fb80ed7dfcf9ec6a4d79766f3cf18b",
  },
  gh: {
    url: "https://github.com/cli/cli/releases/download/v2.108.0/gh_2.108.0_linux_amd64.tar.gz",
    sha256: "09e70fd99387e52be0194131aafbac111d3404970ccc0a936f77654bba5f691e",
  },
  linear: {
    url: "https://github.com/alexshpunt/linear-axi/releases/download/v0.4.4/hc-linear.tgz",
    sha256: "0a5f48869be94f6a80c10db3b0e4178455300213ec58736a1b2bd28246fbb7b4",
  },
  websearch: {
    url: "https://github.com/alexshpunt/websearch-axi/releases/download/v0.2.1/websearch-axi.tgz",
    sha256: "7145529fbd932a2231597fae56f12cbf23223b6b95388bf059c0b7d53ddd5219",
  },
};

/** agent-browser puts Chrome there. */
const CHROME_FOLDER = path.join(homedir(), ".agent-browser/browsers");
/** What Chrome needs and a small Linux does not have. `apt-get` adds what these packages need. */
const CHROME_PACKAGES = [
  "libasound2", "libatk-bridge2.0-0", "libatk1.0-0", "libatspi2.0-0", "libcairo2", "libcups2", "libdbus-1-3",
  "libexpat1", "libgbm1", "libglib2.0-0", "libnspr4", "libnss3", "libpango-1.0-0", "libx11-6", "libxcb1",
  "libxcomposite1", "libxdamage1", "libxext6", "libxfixes3", "libxkbcommon0", "libxrandr2",
];
const FONT_PACKAGES = ["fontconfig-config", "fonts-liberation"];
const FONT_FOLDERS = ["/usr/share/fonts", "/usr/local/share/fonts", "~/.fonts", "~/.local/share/fonts"];

export async function install(root, name) {
  const program = PROGRAMS[name];
  const folder = path.join(root, program.folder);
  const complete = path.join(folder, "complete");
  const command = path.join(folder, name);
  // An older Circus installed the same version with another name of the command.
  if (!existsSync(complete) || !existsSync(command)) {
    await mkdir(folder, { recursive: true });
    await program.install(folder, command);
    await writeFile(complete, "");
  }
  await writeCommand(path.join(root, "bin", name), [`exec ${quoted(command)} "$@"`]);
  await removeOthers(root, program.folder);
}

/** Removes the other versions of the program. */
async function removeOthers(root, current) {
  const name = current.slice(0, current.lastIndexOf("-") + 1);
  const others = (await readdir(root)).filter((folder) => folder.startsWith(name) && folder !== current);
  for (const folder of others) await rm(path.join(root, folder), { recursive: true, force: true });
}

async function installDesktop(folder, command) {
  await unpack(await download(FILES.desktop, folder), folder);
  await writeCommand(command, [`exec node ${quoted(path.join(folder, "package/bin/desktop-axi"))} "$@"`]);
  // The first command downloads the driver of 159 MB. Later it would let an agent wait. Without a desktop, such as
  // before the user logs in, it fails, and the next command of an agent downloads the driver.
  await run(command, [], { timeout: 20 * MINUTE, env: { ...process.env, DESKTOP_AXI_SESSION: "circus-install" } }).catch(
    (error) => console.error(`desktop-axi has no driver yet: ${reason(error)}`),
  );
}

async function installGitHub(folder, command) {
  await unpack(await download(FILES.github, folder), folder);
  const archive = await download(FILES.gh, folder);
  await unpack(archive, folder);
  const gh = path.join(folder, path.basename(archive, ".tar.gz"), "bin");
  await writeCommand(command, [
    // A `gh` of the user comes first.
    `export PATH="$PATH:"${quoted(gh)}`,
    `exec node ${quoted(path.join(folder, "package/dist/bin.js"))} "$@"`,
  ]);
  await run(command, ["--help"], { timeout: MINUTE });
}

async function installLinear(folder, command) {
  await unpack(await download(FILES.linear, folder), folder);
  await writeCommand(command, [`exec node ${quoted(path.join(folder, "package/dist/bin.js"))} "$@"`]);
  await run(command, ["--help"], { timeout: MINUTE });
}

async function installWebsearch(folder, command) {
  await unpack(await download(FILES.websearch, folder), folder);
  await writeCommand(command, [
    // Its texts show this name.
    "export WEBSEARCH_COMMAND='hc websearch'",
    `exec node ${quoted(path.join(folder, "package/bin/websearch-axi"))} "$@"`,
  ]);
  await run(command, ["--help"], { timeout: MINUTE });
}

async function installBrowser(folder, command) {
  const program = await download(FILES.browser, folder);
  await chmod(program, 0o755);
  await unpack(await download(FILES.browserPackage, folder), folder);
  const chrome = await installChrome(program, folder);

  const libraries = path.join(folder, "libraries");
  const lines = [
    `export AGENT_BROWSER_SKILLS_DIR=${quoted(path.join(folder, "package/skill-data"))}`,
    // The user cannot update this copy.
    "export AGENT_BROWSER_NO_VERSION_CHECK=1",
    // By default all agents share one browser, and it never ends.
    'export AGENT_BROWSER_SESSION="${AGENT_BROWSER_SESSION:-${HC_TERMINAL_ID:-default}}"',
    'export AGENT_BROWSER_IDLE_TIMEOUT_MS="${AGENT_BROWSER_IDLE_TIMEOUT_MS:-1800000}"',
  ];
  const lacksLibraries = (await missingLibraries(chrome)).length > 0;
  const lacksFonts = !existsSync("/etc/fonts/fonts.conf") || !(await hasFonts());
  if (lacksLibraries || lacksFonts) {
    await unpackPackages(
      [...(lacksLibraries ? CHROME_PACKAGES : []), ...(lacksFonts ? FONT_PACKAGES : [])],
      libraries,
    );
  }
  if (lacksLibraries) {
    const folders = ["usr/lib/x86_64-linux-gnu", "lib/x86_64-linux-gnu"].map((name) => path.join(libraries, name));
    const missing = await missingLibraries(chrome, folders.join(":"));
    if (missing.length > 0) throw new Error(`Chrome needs ${missing.join(", ")}`);
    lines.push(`export LD_LIBRARY_PATH=${quoted(folders.join(":"))}"\${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"`);
  }
  if (lacksFonts) {
    const settings = path.join(libraries, "etc/fonts/fonts.conf");
    const own = `<dir>${path.join(libraries, "usr/share/fonts")}</dir>`;
    const text = await readFile(settings, "utf8");
    if (!text.includes(own)) await writeFile(settings, text.replace("<dir>", `${own}\n\t<dir>`));
    lines.push(`export FONTCONFIG_FILE=${quoted(settings)}`);
  }
  await writeCommand(command, [...lines, `exec ${quoted(program)} "$@"`]);
  await tryBrowser(folder, command);
}

/**
 * agent-browser takes a half-unpacked Chrome for a complete one, so a mark stays until the end of the install. It lists
 * what the user had there before, because only the rest is ours to remove.
 */
export async function installChrome(program, folder) {
  const begun = path.join(folder, "chrome-begun");
  if (existsSync(begun)) {
    const before = (await readFile(begun, "utf8")).split("\n");
    const ours = (await browsers()).filter((name) => !before.includes(name));
    for (const name of ours) await rm(path.join(CHROME_FOLDER, name), { recursive: true, force: true });
  }
  if (!(await findChrome())) {
    await writeFile(begun, (await browsers()).join("\n"));
    await run(program, ["install"], { timeout: 20 * MINUTE });
    await rm(begun);
  }
  const chrome = await findChrome();
  if (!chrome) throw new Error("agent-browser installed no Chrome");
  return chrome;
}

/** Chrome can start and then end at the first text, for example without fonts. */
async function tryBrowser(folder, command) {
  const own = { AGENT_BROWSER_SESSION: "circus-install", AGENT_BROWSER_IDLE_TIMEOUT_MS: `${MINUTE}` };
  const options = { timeout: MINUTE, env: { ...process.env, ...own } };
  const picture = path.join(folder, "try.png");
  try {
    await run(command, ["open", "data:text/html,<h1>Circus</h1>"], options);
    await run(command, ["screenshot", picture], options);
  } finally {
    await run(command, ["close"], options).catch(() => {});
    await rm(picture, { force: true });
  }
}

async function browsers() {
  return readdir(CHROME_FOLDER).catch(() => []);
}

async function findChrome() {
  return (await browsers()).map((version) => path.join(CHROME_FOLDER, version, "chrome")).find((file) => existsSync(file));
}

async function missingLibraries(program, folders = "") {
  const { stdout } = await run("ldd", [program], { env: { ...process.env, LD_LIBRARY_PATH: folders } });
  return [...stdout.matchAll(/^\s*(\S+) => not found/gm)].map(([, library]) => library);
}

async function hasFonts() {
  for (const folder of FONT_FOLDERS) {
    const files = await readdir(folder.replace("~", homedir()), { recursive: true }).catch(() => []);
    if (files.some((file) => /\.(ttf|otf|ttc)$/i.test(file))) return true;
  }
  return false;
}

/**
 * Unpacks packages of this Debian or Ubuntu into a folder. This needs no password and changes nothing in the system.
 * `apt-get` checks the signatures, and leaves out the packages that the system has.
 */
async function unpackPackages(packages, folder) {
  if (!existsSync("/usr/bin/apt-get"))
    throw new Error("Chrome needs libraries or fonts that this Linux does not have, and only apt-get can bring them");
  const apt = `${folder}-apt`;
  await rm(folder, { recursive: true, force: true });
  await mkdir(folder, { recursive: true });
  await mkdir(path.join(apt, "lists/partial"), { recursive: true });
  await mkdir(path.join(apt, "cache/archives/partial"), { recursive: true });
  const settings = [
    `Dir::State::lists=${apt}/lists`, `Dir::Cache=${apt}/cache`, "Debug::NoLocking=1", "APT::Sandbox::User=",
  ].flatMap((setting) => ["-o", setting]);
  const options = { timeout: 10 * MINUTE, maxBuffer: 64 * 1024 * 1024 };
  await run("apt-get", [...settings, "update"], options);
  // Since 2024, some packages have a new name.
  const { stdout } = await run("apt-cache", [...settings, "pkgnames"], options);
  const known = new Set(stdout.split("\n"));
  const names = packages.map((name) => (known.has(`${name}t64`) ? `${name}t64` : name));
  const download = ["install", "--yes", "--no-install-recommends", "--download-only"];
  await run("apt-get", [...settings, ...download, ...names], options);
  const archives = path.join(apt, "cache/archives");
  for (const file of (await readdir(archives)).filter((file) => file.endsWith(".deb")))
    await run("dpkg-deb", ["--extract", path.join(archives, file), folder], options);
  await rm(apt, { recursive: true, force: true });
}

/** A file with the correct checksum stays after a failure. */
export async function download({ url, sha256 }, folder, pause = 2_000) {
  const target = path.join(folder, path.basename(url));
  if (existsSync(target) && (await sha256Of(target)) === sha256) return target;
  await fetchInto(target, url, pause);
  if ((await sha256Of(target)) === sha256) return target;
  await rm(target);
  throw new Error(`The checksum of ${url} is wrong`);
}

/** A server fails for a moment more often than an install, so it gets four attempts with longer and longer pauses. */
async function fetchInto(target, url, pause, attempts = 4) {
  try {
    const response = await fetch(url, { signal: AbortSignal.timeout(20 * MINUTE) });
    if (!response.ok) {
      const error = new Error(`${url} answered with HTTP ${response.status}`);
      throw Object.assign(error, { isFinal: response.status < 500 });
    }
    await pipeline(Readable.fromWeb(response.body), createWriteStream(target));
  } catch (error) {
    if (error.isFinal || attempts === 1) throw error;
    await setTimeout(pause);
    await fetchInto(target, url, pause * 2, attempts - 1);
  }
}

async function sha256Of(file) {
  const hash = createHash("sha256");
  const handle = await open(file);
  await pipeline(handle.createReadStream(), hash);
  return hash.digest("hex");
}

async function unpack(archive, folder) {
  await run("tar", ["--extract", "--gzip", "--file", archive, "--directory", folder]);
}

/** An agent can start the command at the same moment, so the file changes at once. */
async function writeCommand(file, lines) {
  await mkdir(path.dirname(file), { recursive: true });
  const next = `${file}.next`;
  await writeFile(next, ["#!/bin/sh", ...lines, ""].join("\n"), { mode: 0o755 });
  await rename(next, file);
}

/** The host holds the other end of the input. The installer leads a process group, so its programs end too. */
export function endWithHost() {
  process.stdin.on("end", () => process.kill(0, "SIGKILL")).resume();
  process.stdin.unref();
}

function quoted(text) {
  return `'${text.replaceAll("'", `'\\''`)}'`;
}

function reason(error) {
  return [error.message, error.cause?.message, error.stderr, error.stdout].filter(Boolean).join("\n").slice(0, 2_000);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  endWithHost();
  const [root, name] = process.argv.slice(2);
  await install(root, name).catch((error) => {
    console.error(reason(error));
    process.exitCode = 1;
  });
}
