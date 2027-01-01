// Runs an agent host of its own and follows its journal.
import { spawn } from "node:child_process";
import { once } from "node:events";
import { connect as connectHttp } from "node:http2";
import { connect } from "node:net";
import { join, resolve } from "node:path";
import { text } from "node:stream/consumers";
import { fileURLToPath } from "node:url";

/** The host is a part of circus. The path must be absolute, because the keepers of the agents start through a link to it. */
export const program = resolve(process.env.HC ?? fileURLToPath(new URL("../../../target/debug/herdr-core", import.meta.url)));

/** An agent that starts from here must not think that it runs inside another agent. */
const FOREIGN = /^(HERDR|HC_|PI_|CLAUDE|CODEX_THREAD)/;

export const ownEnvironment = () =>
  Object.fromEntries(Object.entries(process.env).filter(([name]) => !FOREIGN.test(name)));

export class Host {
  lines = [];
  #waiting = new Set();
  #process;
  #http;
  #folder;
  #env;

  /** `folder` is what the host remembers. Its path must be short, because the path of a socket has a limit. */
  async start(folder = this.#folder, env = this.#env) {
    [this.#folder, this.#env] = [folder, env];
    const socket = join(folder, "host.sock");
    // The host ends when its input ends.
    this.#process = spawn(program, ["agent-host", "host", socket, join(folder, "agents"), program], {
      stdio: ["pipe", "ignore", "inherit"],
      env: { ...ownEnvironment(), ...env },
    });
    await this.connect(() => connect(socket));
  }

  /** Follows the journal over the connection that `open` makes. */
  async connect(open) {
    for (let attempt = 0; ; attempt += 1) {
      try {
        this.#http = connectHttp("http://agents", { createConnection: open });
        // Each request reports the failure too.
        this.#http.on("error", () => {});
        this.#follow(await this.#ask("GET", "/journal"), this.last);
        return;
      } catch (error) {
        if (attempt === 50) throw error;
        await new Promise((resolve) => setTimeout(resolve, 100));
      }
    }
  }

  /** Answers with the stream of the body. */
  #ask(method, path, body) {
    return new Promise((resolve, reject) => {
      const request = this.#request(method, path, body);
      request.once("error", reject);
      request.once("response", async (headers) => {
        if (headers[":status"] < 300) return resolve(request);
        reject(new Error(await text(request)));
      });
    });
  }

  #request(method, path, body) {
    const request = this.#http.request({ ":method": method, ":path": path, "content-type": "application/json" });
    request.end(body && JSON.stringify(body));
    return request;
  }

  /** The answer to a request of a window. */
  async json(method, path, body) {
    const request = this.#request(method, path, body);
    // A short answer can be over before its headers are read, and then its text is gone.
    const [[headers], answer] = await Promise.all([once(request, "response"), text(request)]);
    if (headers[":status"] >= 300) throw new Error(answer);
    return JSON.parse(answer);
  }

  get last() {
    return this.lines.at(-1)?.seq ?? 0;
  }

  async send(agent, message) {
    const answer = await this.#ask("POST", `/agents/${agent}/messages`, { jsonrpc: "2.0", ...message });
    answer.resume();
  }

  async changeSettings(change) {
    const { settings } = await this.json("GET", "/settings");
    const answer = await this.#ask("PUT", "/settings", { ...settings, ...change });
    answer.resume();
  }

  async stopAgent(agent) {
    const answer = await this.#ask("POST", `/agents/${agent}/stop`);
    answer.resume();
  }

  /** The first line that passes the test, now or later. */
  until(what, test, seconds = 180) {
    const known = this.lines.find(test);
    if (known) return Promise.resolve(known);
    return new Promise((resolve, reject) => {
      const waiter = { test, resolve };
      this.#waiting.add(waiter);
      setTimeout(() => {
        if (this.#waiting.delete(waiter)) reject(new Error(`No ${what} after ${seconds} s`));
      }, seconds * 1000).unref();
    });
  }

  /** The agents work on meanwhile. The lines of the next host continue the numbers of this one. */
  async restart(pause = 0) {
    await this.close();
    await new Promise((resolve) => setTimeout(resolve, pause * 1000));
    await this.start();
  }

  close() {
    return new Promise((resolve) => {
      this.#process.once("exit", resolve);
      this.#process.stdin.end();
    });
  }

  /** `before` is the number of the last line of the host before. */
  async #follow(body, before) {
    let rest = "";
    try {
      for await (const piece of body.setEncoding("utf8")) {
        const events = (rest + piece).split("\n");
        rest = events.pop();
        for (const event of events) if (event.startsWith("data:")) this.#take(numbered(JSON.parse(event.slice(5)), before));
      }
    } catch {
      // The host ended.
    }
  }

  #take(line) {
    this.lines.push(line);
    for (const waiter of [...this.#waiting]) {
      if (!waiter.test(line)) continue;
      this.#waiting.delete(waiter);
      waiter.resolve(line);
    }
  }
}

const numbered = (line, before) => ({
  ...line,
  seq: line.seq + before,
  ...(line.cause != null && { cause: line.cause + before }),
});
