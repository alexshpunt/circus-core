// Runs an agent host of its own and follows its journal.
import { spawn } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:net";
import { fileURLToPath } from "node:url";

const program = fileURLToPath(new URL("../target/debug/circus-host", import.meta.url));

/** An agent that starts from here must not think that it runs inside another agent. */
const FOREIGN = /^(HERDR|HC_|PI_|CLAUDE|CODEX_THREAD)/;

export class Host {
  lines = [];
  #waiting = new Set();
  #process;
  #address;
  #env;

  async start(env = this.#env) {
    this.#env = env;
    this.#address = `127.0.0.1:${await freePort()}`;
    const own = Object.entries(process.env).filter(([name]) => !FOREIGN.test(name));
    this.#process = spawn(program, [], {
      stdio: ["ignore", "ignore", "inherit"],
      env: { CIRCUS_CORE: "hc", ...Object.fromEntries(own), ...env, CIRCUS_HOST_ADDRESS: this.#address },
    });
    for (let attempt = 0; ; attempt += 1) {
      try {
        const response = await fetch(`http://${this.#address}/journal`);
        this.#follow(response.body, this.last);
        return;
      } catch (error) {
        if (attempt === 50) throw error;
        await new Promise((resolve) => setTimeout(resolve, 100));
      }
    }
  }

  get last() {
    return this.lines.at(-1)?.seq ?? 0;
  }

  async send(agent, message) {
    const response = await fetch(`http://${this.#address}/agents/${agent}/messages`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", ...message }),
    });
    if (!response.ok) throw new Error(await response.text());
  }

  async stopAgent(agent) {
    await fetch(`http://${this.#address}/agents/${agent}/stop`, { method: "POST" });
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
    await this.start(this.#env);
  }

  close() {
    return new Promise((resolve) => {
      this.#process.once("exit", resolve);
      this.#process.kill("SIGINT");
    });
  }

  /** `before` is the number of the last line of the host before. */
  async #follow(body, before) {
    let rest = "";
    try {
      for await (const text of body.pipeThrough(new TextDecoderStream())) {
        const events = (rest + text).split("\n");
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

async function freePort() {
  const server = createServer().listen(0, "127.0.0.1");
  await once(server, "listening");
  const { port } = server.address();
  server.close();
  await once(server, "close");
  return port;
}
