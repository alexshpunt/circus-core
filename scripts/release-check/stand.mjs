// A user of its own for the check: a home folder with an installed core and with agents that need no model. Nothing of it
// reaches the core of the real user.
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const ROOT = resolve(import.meta.dirname, "../..");
const FAKES = join(ROOT, "crates/agent-host/tests");
/** The adapters of Codex and Claude Code behave alike, so they have one stand-in. */
const AGENTS = {
  pi: join(import.meta.dirname, "pi.mjs"),
  "codex-acp": join(FAKES, "fake-codex.mjs"),
  "claude-agent-acp": join(FAKES, "fake-codex.mjs"),
  opencode: join(FAKES, "fake-opencode.mjs"),
};
const COMMAND_LIMIT_MS = 60_000;
const WAIT_LIMIT_MS = 30_000;
const LOOK_AGAIN_MS = 50;

export class Stand {
  // Short, because a socket has a path of 108 bytes at most.
  home = mkdtempSync("/tmp/hc-check-");
  environment = {
    HOME: this.home,
    PATH: "/usr/local/bin:/usr/bin:/bin",
    SHELL: "/bin/sh",
    LANG: "C.UTF-8",
    HC_SESSION: "check",
    XDG_RUNTIME_DIR: this.folder("run"),
    XDG_STATE_HOME: this.folder("state"),
    XDG_CONFIG_HOME: this.folder("config"),
  };

  constructor() {
    const programs = this.folder("agents");
    for (const [name, script] of Object.entries(AGENTS)) {
      const program = join(programs, name);
      writeFileSync(program, `#!/bin/sh\nexec '${process.execPath}' '${script}' "$@"\n`);
      chmodSync(program, 0o755);
    }
    writeFileSync(join(this.home, ".profile"), `PATH='${programs}:${this.home}/.local/bin':"$PATH"\n`);
  }

  folder(name) {
    const folder = join(this.home, name);
    mkdirSync(folder, { recursive: true, mode: 0o700 });
    return folder;
  }

  installRelease() {
    this.run("sh", [join(ROOT, "distribution/fork-install.sh")]);
    const own = join(this.home, ".local/bin/circus-core");
    if (spawnSync(own, ["__is-circus-core"], { env: this.environment, timeout: COMMAND_LIMIT_MS }).status === 0) return;
    // The installer of such a release used the former name.
    renameSync(own, join(this.home, ".local/bin/herdr-core"));
    rmSync(join(this.home, ".local/bin/circus"));
    symlinkSync("herdr-core", join(this.home, ".local/bin/circus"));
  }

  run(program, args) {
    return execFileSync(program, args, { env: this.environment, cwd: this.home, encoding: "utf8", timeout: COMMAND_LIMIT_MS });
  }

  /** A release from before the name circus-core has the former one until a command finds that nothing runs. */
  get hcPath() {
    return this.ownOr(".local/bin", "circus-core", "herdr-core");
  }

  /** The state folder of the core. */
  get stateFolder() {
    return join(this.ownOr("state", "circus-core", "herdr-core"), "check");
  }

  ownOr(folder, own, former) {
    const path = join(this.home, folder, own);
    return !existsSync(path) && existsSync(join(this.home, folder, former)) ? join(this.home, folder, former) : path;
  }

  hc(...args) {
    return this.run(this.hcPath, args);
  }

  ask(...args) {
    return JSON.parse(this.hc("--json", ...args));
  }

  /** Without the name in front of it, which is the one that started the program. */
  version(program = this.hcPath) {
    return this.run(program, ["--version"]).trim().split(" ").at(-1);
  }

  /** The names under which a shell of the user finds the core. */
  commands() {
    const installed = readdirSync(dirname(this.hcPath)).filter((name) => name !== basename(this.hcPath));
    return installed.filter((name) => realpathSync(join(dirname(this.hcPath), name)) === realpathSync(this.hcPath));
  }

  corePid() {
    return this.ask("server", "status").pid;
  }

  /** Each process of this user: the core, the terminals and the agents. */
  processes() {
    const mark = `HOME=${this.home}\0`;
    const all = readdirSync("/proc").filter((name) => /^\d+$/.test(name)).map(describe);
    return all.filter((process) => process?.environment.includes(mark));
  }

  hostPid() {
    return this.processes().find(({ command }) => command.includes("\0agent-host\0host\0"))?.pid;
  }

  /** The program that a terminal runs. */
  programIn(terminal) {
    return this.processes().find(({ environment, parent }) => {
      const isIn = (process) => process?.environment.includes(`HC_TERMINAL_ID=${terminal}\0`);
      return isIn({ environment }) && !isIn(describe(parent));
    });
  }

  /** A chat has a terminal whose program, the keeper, runs the agent. */
  agentPid({ terminal }) {
    const keeper = this.programIn(terminal);
    return this.processes().find(({ parent }) => parent === keeper.pid).pid;
  }

  terminals() {
    return this.ask("ls").terminals.map(({ address }) => address);
  }

  /** The terminal that `run` opens. */
  async terminalOf(run) {
    const before = this.terminals();
    await run();
    return until("new terminal", () => this.terminals().find((terminal) => !before.includes(terminal)));
  }

  async crashCore() {
    const pid = this.corePid();
    kill(pid);
    await this.endOf(pid);
  }

  /**
   * A window that connects to a core at its end gets no answer. A program loses its environment first, so `processes()`
   * misses it while its last threads still hold the socket.
   */
  endOf(pid) {
    return until("end of the core", () => !existsSync(`/proc/${pid}`));
  }

  /** Puts another core in the place of the installed one. A program can still run from the old file, so that file is not written. */
  replaceCore(program) {
    // Without the file, hcPath is another one.
    const path = this.hcPath;
    rmSync(path);
    copyFileSync(program, path);
  }

  /** Kills all processes at once, as a power cut does. */
  loseEverything() {
    for (const { pid } of this.processes()) kill(pid);
    rmSync(this.environment.XDG_RUNTIME_DIR, { recursive: true });
    this.folder("run");
  }

  /** What helps to find the cause of a failure. */
  logs() {
    const folder = this.stateFolder;
    const names = existsSync(folder) ? readdirSync(folder).filter((name) => name.endsWith(".log")) : [];
    return names.map((name) => `--- ${name}\n${readFileSync(join(folder, name), "utf8").slice(-4000)}`).join("\n");
  }

  remove() {
    for (const { pid } of this.processes()) kill(pid);
    rmSync(this.home, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
}

function describe(pid) {
  const read = (name) => readFileSync(`/proc/${pid}/${name}`, "utf8");
  try {
    // The name of the program in the second field can have spaces.
    const [, parent] = read("stat").split(") ").at(-1).split(" ");
    return { pid: Number(pid), parent: Number(parent), command: read("cmdline"), environment: read("environ") };
  } catch {
    // It ended, or it belongs to somebody else.
    return undefined;
  }
}

export function kill(pid) {
  try {
    process.kill(pid, "SIGKILL");
  } catch (error) {
    // It ended by itself, for example with the core.
    if (error.code !== "ESRCH") throw error;
  }
}

/** Waits until `look` returns something and returns that. */
export async function until(what, look) {
  const end = Date.now() + WAIT_LIMIT_MS;
  while (Date.now() < end) {
    const found = await look();
    if (found) return found;
    await sleep(LOOK_AGAIN_MS);
  }
  throw new Error(`No ${what} after ${WAIT_LIMIT_MS / 1000} s`);
}
