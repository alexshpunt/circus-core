// Installs one program for the agents: `node install.mjs <folder> <command>`, where the command is the word after `circus`
// or the name of an adapter.
// `circus` finds a program in the folder `bin` only after it worked here. A second run continues after a failure.

import { execFile, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { createWriteStream, existsSync } from "node:fs";
import { chmod, copyFile, mkdir, open, readdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { setTimeout } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const MINUTE = 60_000;
const IS_WINDOWS = process.platform === "win32";
const IS_MAC = process.platform === "darwin";
const HERE = `${process.platform}-${process.arch}`;

/**
 * For a new version, change the address, the checksum and the name of the folder. A change of the command that an install
 * writes needs a new folder too, because a complete install stays as it is.
 */
export const PROGRAMS = {
  // The last number counts the changes of the command.
  browser: { folder: "agent-browser-0.45.1.1", install: installBrowser },
  // For a new version, change also the lists of the packages in `adapters`.
  "claude-agent-acp": { folder: "claude-agent-acp-0.120.1", install: installAdapter },
  codemode: { folder: "codemode-0.13.0", install: installCodemode },
  "codex-acp": { folder: "codex-acp-2.18.0", install: installAdapter },
  desktop: { folder: "desktop-axi-0.3.1", install: installDesktop },
  github: { folder: "gh-axi-0.4.2", install: installGitHub },
  linear: { folder: "linear-axi-0.4.8", install: installLinear },
  // The installs in `websearch-axi-0.2.2` have the former name of the command of Circus in their texts.
  websearch: { folder: "websearch-axi-0.2.2.1", install: installWebsearch },
};
const FILES = {
  browser: {
    "darwin-arm64": {
      url: "https://github.com/vercel-labs/agent-browser/releases/download/v0.45.1/agent-browser-darwin-arm64",
      sha256: "2d066f18d715ef7e89eb5bd4026cd2a266e9532c9e1dcd07fe018bdf87183fc7",
    },
    "darwin-x64": {
      url: "https://github.com/vercel-labs/agent-browser/releases/download/v0.45.1/agent-browser-darwin-x64",
      sha256: "8bedfd15ffc822f171ea835272d2afb0524489ecbf1204ea4d52d8c8dcf17e7b",
    },
    "linux-x64": {
      url: "https://github.com/vercel-labs/agent-browser/releases/download/v0.45.1/agent-browser-linux-x64",
      sha256: "02a8212b11c45807eea77cee4dd3cd394f5b7574106d3b7f9d289fc23b934603",
    },
    "win32-x64": {
      url: "https://github.com/vercel-labs/agent-browser/releases/download/v0.45.1/agent-browser-win32-x64.exe",
      sha256: "a90d64f8b010b0fcba570b4835ccbf8e5b6ca3b0ac9bc325ecb03fa96b19fa29",
    },
  }[HERE],
  browserPackage: {
    url: "https://registry.npmjs.org/agent-browser/-/agent-browser-0.45.1.tgz",
    sha256: "a53242fcac9709ea795726da14d622a2dcdd11a7aa7c82749ce16511ce430526",
  },
  /** Its command `agent-browser` connects to browsers and programs on Windows, also from WSL and on another computer. */
  browserConnections: {
    url: "https://registry.npmjs.org/pi-agent-computer-use/-/pi-agent-computer-use-1.0.0.tgz",
    sha256: "9c50604f929411505438db4b14596e75cccb3b16292327e0bbde9a2dafe6555e",
  },
  codemode: {
    url: "https://github.com/alexshpunt/agent-ide/releases/download/codemode-v0.13.0/circus-codemode.tgz",
    sha256: "1d2df79382f3dd5677b581234d63a500091922aec926e82c1435b3eb23334101",
  },
  desktop: {
    url: "https://github.com/alexshpunt/desktop-axi/releases/download/v0.3.1/circus-desktop.tgz",
    sha256: "8ffef83a71feb049bc77cadf2089935f30adb51ac5d9ecdd05e1180f1b1fe825",
  },
  github: {
    url: "https://github.com/alexshpunt/gh-axi/releases/download/v0.4.2/circus-github.tgz",
    sha256: "c2e20c0c8b98a84840b688176fe5f6fc94e04a2566745b7283e4ef96372df51a",
  },
  gh: {
    "darwin-arm64": {
      url: "https://github.com/cli/cli/releases/download/v2.108.0/gh_2.108.0_macOS_arm64.zip",
      sha256: "1d64e18a3b08c9c22109179b4c7e71efee59851afdcf36a67f0dbedbb77dc509",
    },
    "darwin-x64": {
      url: "https://github.com/cli/cli/releases/download/v2.108.0/gh_2.108.0_macOS_amd64.zip",
      sha256: "6cbee34b495083414c5d24539741b1cd0628ac96f8ee1007ca205f1a4a3f50c4",
    },
    "linux-x64": {
      url: "https://github.com/cli/cli/releases/download/v2.108.0/gh_2.108.0_linux_amd64.tar.gz",
      sha256: "09e70fd99387e52be0194131aafbac111d3404970ccc0a936f77654bba5f691e",
    },
    "win32-x64": {
      url: "https://github.com/cli/cli/releases/download/v2.108.0/gh_2.108.0_windows_amd64.zip",
      sha256: "fbf16c540c4c167fd0b55da15e52cd62ee47a36bdb54e3092583699eff301ef7",
    },
  }[HERE],
  linear: {
    url: "https://github.com/alexshpunt/linear-axi/releases/download/v0.4.8/circus-linear.tgz",
    sha256: "f2d6cbd6bf80b2248eeac0a8038e43a0ef45e1d55508297964cab39f60b7a246",
  },
  websearch: {
    url: "https://github.com/alexshpunt/websearch-axi/releases/download/v0.2.2/websearch-axi.tgz",
    sha256: "ea3a734fb76c222d7228e4e72cce2821c279522a803f8d41b26f1694d2c2aca9",
  },
};

/** agent-browser puts Chrome there. */
const CHROME_FOLDER = path.join(homedir(), ".agent-browser/browsers");
const APP_OF_MAC = "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing";
/** agent-browser looks in all of these. */
const CHROME_OF_MAC = [APP_OF_MAC, `chrome-mac-arm64/${APP_OF_MAC}`, `chrome-mac-x64/${APP_OF_MAC}`];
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
  const command = path.join(folder, commandFile(name));
  // An older Circus installed the same version with another name of the command.
  if (!existsSync(complete) || !existsSync(command)) {
    await mkdir(folder, { recursive: true });
    await program.install(folder, command, name);
    await writeFile(complete, "");
  }
  await writeCommand(path.join(root, "bin", commandFile(name)), { start: command });
  await removeOthers(root, program.folder);
}

/**
 * Removes the other versions of the program. One that still runs, such as the tool of an open chat, reads its files later
 * too. It goes after a later start of the host.
 */
export async function removeOthers(root, current) {
  const name = current.slice(0, current.lastIndexOf("-") + 1);
  const running = await runningCommands();
  const isOld = (folder) => folder.startsWith(name) && folder !== current;
  const isUsed = (folder) => running.some((command) => command.includes(path.join(root, folder) + path.sep));
  for (const folder of (await readdir(root)).filter((folder) => isOld(folder) && !isUsed(folder))) {
    await rm(path.join(root, folder), { recursive: true, force: true }).catch((error) => {
      // Windows does not remove a program that runs. The next start of the host does.
      if (!IS_WINDOWS) throw error;
    });
  }
}

/** The command lines of all processes. Windows has no such list, and it does not remove a program that runs. */
async function runningCommands() {
  if (IS_MAC) {
    // The full path, because the `PATH` of the user can have another ps.
    const { stdout } = await run("/bin/ps", ["-axww", "-o", "command="], { maxBuffer: 64 * 1024 * 1024 });
    return stdout.split("\n");
  }
  const processes = (await readdir("/proc").catch(() => [])).filter((name) => /^\d+$/.test(name));
  // A process can end meanwhile.
  return Promise.all(processes.map((id) => readFile(`/proc/${id}/cmdline`, "utf8").catch(() => "")));
}

/** The adapter brings its agent, so it has 170 MB. npm compares the hash of each package with the list of the host. */
async function installAdapter(folder, command, name) {
  const lists = path.join(folder, "../adapters", name);
  for (const file of ["package.json", "package-lock.json"]) await copyFile(path.join(lists, file), path.join(folder, file));
  // None of the packages needs a script for its install.
  const options = ["ci", "--ignore-scripts", "--no-audit", "--no-fund", "--no-update-notifier"];
  await runNpm(options, { cwd: folder, timeout: 20 * MINUTE });
  await writeCommand(command, { script: path.join(folder, "node_modules/@agentclientprotocol", name, "dist/index.js") });
  await tryAdapter(command);
}

/** The npm of this Node.js, because the one of Circus is not in `PATH`. A Linux can have npm in another package. */
async function runNpm(args, options) {
  const folder = path.dirname(process.execPath);
  const own = ["node_modules", "../lib/node_modules"].map((modules) => path.join(folder, modules, "npm/bin/npm-cli.js"));
  const script = own.find((file) => existsSync(file));
  if (script) return run(process.execPath, [script, ...args], options);
  if (IS_WINDOWS) throw new Error(`There is no npm next to ${process.execPath}`);
  return run("npm", args, options);
}

/** Says hello as the host does. This needs no login. */
export async function tryAdapter(command) {
  const [program, args] = IS_WINDOWS ? [process.execPath, [command]] : [command, []];
  const adapter = spawn(program, args, { stdio: ["pipe", "pipe", "pipe"], windowsHide: true, timeout: MINUTE });
  let errors = "";
  adapter.stderr.on("data", (text) => (errors += text));
  adapter.stdin.on("error", () => {});
  const gone = new Promise((resolve) => adapter.on("close", resolve).on("error", (error) => resolve((errors += error.message))));
  const hello = { protocolVersion: 1, clientCapabilities: {} };
  adapter.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: hello })}\n`);
  let works = false;
  for await (const line of createInterface({ input: adapter.stdout })) {
    works = line.includes('"protocolVersion"');
    if (works) break;
  }
  adapter.kill();
  await gone;
  if (!works) throw new Error(`The adapter does not answer: ${errors}`);
}

async function installCodemode(folder, command) {
  await unpack(await download(FILES.codemode, folder), folder);
  await writeCommand(command, { script: path.join(folder, "package/dist/main.js") });
  await runCommand(command, ["check"], { timeout: MINUTE });
}

async function installDesktop(folder, command) {
  await unpack(await download(FILES.desktop, folder), folder);
  await writeCommand(command, { script: path.join(folder, "package/bin/desktop-axi") });
  // The first command downloads the driver of 159 MB. Later it would let an agent wait. Without a desktop, such as
  // before the user logs in, it fails, and the next command of an agent downloads the driver.
  await runCommand(command, [], { timeout: 20 * MINUTE, env: { ...process.env, DESKTOP_AXI_SESSION: "circus-install" } }).catch(
    (error) => console.error(`desktop-axi has no driver yet: ${reason(error)}`),
  );
}

async function installGitHub(folder, command) {
  await unpack(await download(FILES.github, folder), folder);
  const archive = await download(FILES.gh, folder);
  await unpack(archive, folder);
  // The archive for Windows has no folder of its own.
  const gh = IS_WINDOWS ? path.join(folder, "bin") : path.join(folder, path.basename(archive).replace(/\.(tar\.gz|zip)$/, ""), "bin");
  // A `gh` of the user comes first.
  await writeCommand(command, { lastInPath: gh, script: path.join(folder, "package/dist/bin.js") });
  await runCommand(command, ["--help"], { timeout: MINUTE });
}

async function installLinear(folder, command) {
  await unpack(await download(FILES.linear, folder), folder);
  await writeCommand(command, { script: path.join(folder, "package/dist/bin.js") });
  await runCommand(command, ["--help"], { timeout: MINUTE });
}

async function installWebsearch(folder, command) {
  await unpack(await download(FILES.websearch, folder), folder);
  await writeCommand(command, {
    // Its texts show this name.
    env: { WEBSEARCH_COMMAND: "circus websearch" },
    script: path.join(folder, "package/bin/websearch-axi"),
  });
  await runCommand(command, ["--help"], { timeout: MINUTE });
}

async function installBrowser(folder, command) {
  await unpack(await download(FILES.browserConnections, folder), folder);
  // The command finds the package and its program there.
  const browser = path.join(folder, "node_modules/agent-browser");
  await mkdir(browser, { recursive: true });
  await unpack(await download(FILES.browserPackage, folder), browser, ["--strip-components", "1"]);
  const program = await download(FILES.browser, path.join(browser, "bin"));
  await chmod(program, 0o755);
  const chrome = await installChrome(program, folder);

  await writeCommand(command, {
    env: {
      AGENT_BROWSER_SKILLS_DIR: path.join(browser, "skill-data"),
      // The user cannot update this copy.
      AGENT_BROWSER_NO_VERSION_CHECK: "1",
    },
    // By default all agents share one browser, and it never ends.
    defaults: { AGENT_BROWSER_SESSION: ["$HC_TERMINAL_ID", "default"], AGENT_BROWSER_IDLE_TIMEOUT_MS: ["1800000"] },
    lines: IS_WINDOWS || IS_MAC ? [] : await linesForChrome(chrome, path.join(folder, "libraries")),
    script: path.join(folder, "package/bin/agent-browser"),
  });
  await tryBrowser(folder, command);
}

/** Brings the libraries and fonts that this Linux does not have, and tells how the command finds them. */
async function linesForChrome(chrome, libraries) {
  const lines = [];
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
  return lines;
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
    await runCommand(command, ["open", "data:text/html,<h1>Circus</h1>"], options);
    await runCommand(command, ["screenshot", picture], options);
  } finally {
    await runCommand(command, ["close"], options).catch(() => {});
    await rm(picture, { force: true });
  }
}

async function browsers() {
  return readdir(CHROME_FOLDER).catch(() => []);
}

async function findChrome() {
  const files = IS_WINDOWS ? ["chrome.exe"] : IS_MAC ? CHROME_OF_MAC : ["chrome"];
  const places = (await browsers()).flatMap((version) => files.map((file) => path.join(CHROME_FOLDER, version, file)));
  return places.find((file) => existsSync(file));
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

async function unpack(archive, folder, options = []) {
  // The ones of Windows and macOS know zip too. Git or Homebrew can bring another one that does not.
  const [tar, kind] = IS_WINDOWS ? [systemProgram("tar.exe"), []] : IS_MAC ? ["/usr/bin/tar", []] : ["tar", ["--gzip"]];
  await run(tar, ["--extract", ...kind, "--file", archive, "--directory", folder, ...options]);
}

function systemProgram(name) {
  return path.join(process.env.SystemRoot, "System32", name);
}

/** Windows starts no scripts of a shell without cmd, which changes the arguments. So a command there is for Node.js. */
function commandFile(name) {
  return IS_WINDOWS ? `${name}.mjs` : name;
}

function runCommand(command, args, options) {
  return IS_WINDOWS ? run(process.execPath, [command, ...args], options) : run(command, args, options);
}

/**
 * Writes a command that starts the program `start` or the `script` of Node.js, with the arguments of its caller. The
 * first value of `defaults` that is not empty counts, if the caller has none. `lines` are only for the shell. An agent
 * can start the command at the same moment, so the file changes at once.
 */
export async function writeCommand(file, command) {
  await mkdir(path.dirname(file), { recursive: true });
  const next = `${file}.next`;
  await writeFile(next, IS_WINDOWS ? nodeCommand(command) : shellCommand(command), { mode: 0o755 });
  await rename(next, file);
}

function shellCommand({ env = {}, defaults = {}, lastInPath, lines = [], start, script }) {
  const orElse = (values) => values.reduceRight((rest, value) => (value[0] === "$" ? `\${${value.slice(1)}:-${rest}}` : value));
  return [
    "#!/bin/sh",
    ...Object.entries(env).map(([name, value]) => `export ${name}=${quoted(value)}`),
    ...Object.entries(defaults).map(([name, values]) => `export ${name}="${orElse([`$${name}`, ...values])}"`),
    ...(lastInPath ? [`export PATH="$PATH:"${quoted(lastInPath)}`] : []),
    ...lines,
    `exec ${start ? "" : "node "}${quoted(start ?? script)} "$@"`,
    "",
  ].join("\n");
}

function nodeCommand({ env = {}, defaults = {}, lastInPath, start, script }) {
  const value = (text) => (text[0] === "$" ? `process.env.${text.slice(1)}` : JSON.stringify(text));
  const module = script ?? (start.endsWith(".mjs") ? start : undefined);
  const imported = `process.argv[1] = ${JSON.stringify(module)};\nawait import(${JSON.stringify(module && pathToFileURL(module).href)});`;
  // Ctrl+C goes to the program too, and it decides what to do.
  const spawned = `const { spawn } = await import("node:child_process");
process.on("SIGINT", () => {});
const program = spawn(${JSON.stringify(start)}, process.argv.slice(2), { stdio: "inherit", windowsHide: true });
program.on("error", (error) => {
  console.error(error.message);
  process.exitCode = 1;
});
program.on("exit", (code) => (process.exitCode = code ?? 1));`;
  return [
    ...Object.entries(env).map(([name, text]) => `process.env.${name} = ${value(text)};`),
    ...Object.entries(defaults).map(([name, texts]) => `process.env.${name} ||= ${texts.map(value).join(" || ")};`),
    ...(lastInPath ? [`process.env.PATH += ${JSON.stringify(path.delimiter + lastInPath)};`] : []),
    module ? imported : spawned,
    "",
  ].join("\n");
}

/** The host holds the other end of the input. The installer leads a process group, so its programs end too. */
export function endWithHost() {
  process.stdin.on("end", endWithPrograms).resume();
  process.stdin.unref();
}

function endWithPrograms() {
  if (!IS_WINDOWS) return process.kill(0, "SIGKILL");
  execFile(systemProgram("taskkill.exe"), ["/F", "/T", "/PID", `${process.pid}`]);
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
