// Runs a Herdr Core of its own and talks with its agent host, as a window does. The commands for helpers need the host
// of the core, and the core of the user must not get them.
import { execFile, spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { Duplex } from "node:stream";
import { promisify } from "node:util";
import { Host, ownEnvironment, program } from "./host.mjs";

const run = promisify(execFile);

export class CoreHost extends Host {
  #folder;
  #env;
  #window;

  /** Where the core and its host remember their work. */
  state;

  async start() {
    this.#folder = await mkdtemp(join(tmpdir(), "hc-"));
    const session = `scenarios-${process.pid}`;
    this.state = join(process.env.XDG_STATE_HOME || join(homedir(), ".local/state"), "herdr-core", session);
    // The socket too, because the settings of the user can name the one of their core.
    this.#env = { ...ownEnvironment(), HC_SESSION: session, HC_SOCKET: join(this.#folder, "core.sock") };
    await this.connect(() => {
      this.#window = spawn(program, ["agents", "connect"], { stdio: ["pipe", "pipe", "inherit"], env: this.#env });
      return Duplex.from({ writable: this.#window.stdin, readable: this.#window.stdout });
    });
  }

  /** Runs a command of this core and gives its answer. */
  hc(...args) {
    return this.#hc(this.#env, args);
  }

  /** Runs a command as the agent in `terminal` does. */
  hcAs(terminal, ...args) {
    return this.#hc({ ...this.#env, HC_TERMINAL_ID: terminal }, args);
  }

  async #hc(env, args) {
    // First, because `circus run` gives everything after its program to that program.
    const { stdout } = await run(program, ["--json", ...args], { env });
    return JSON.parse(stdout);
  }

  /** Ends the core with all its terminals. */
  async close() {
    for (const { address } of (await this.hc("ls")).terminals) await this.hc("kill", address).catch(() => {});
    await this.hc("server", "stop");
    this.#window.kill();
    for (const folder of [this.#folder, this.state]) await rm(folder, { recursive: true, force: true });
  }
}
