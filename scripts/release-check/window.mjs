// Talks with the agent host as a window of Circus does: HTTP/2 over the input and output of `circus agents connect`.
import { spawn } from "node:child_process";
import { connect } from "node:http2";
import { createInterface } from "node:readline";
import { Duplex } from "node:stream";

const ANSWER_LIMIT_MS = 30_000;

export class Window {
  #process;
  #http;
  #lastId = 0;
  /** What takes the answer of the agent to a request, by the ID of the request. */
  #waiting = new Map();

  static async open(stand) {
    const window = new Window();
    window.#process = spawn(stand.hcPath, ["agents", "connect"], { env: stand.environment, stdio: ["pipe", "pipe", "inherit"] });
    const { stdin, stdout } = window.#process;
    window.#http = connect("http://agents", { createConnection: () => Duplex.from({ readable: stdout, writable: stdin }) });
    // The end of the host ends the connection. The request that waits then fails.
    window.#http.on("error", () => {});
    await window.#listen();
    return window;
  }

  close() {
    // This ends the connection too. Node.js fails if the connection ends first after its pipes are gone.
    this.#process.kill();
  }

  async get(path) {
    return JSON.parse(await this.text("GET", path));
  }

  /** All texts of the conversation that a window shows. */
  async conversation({ agent, session }) {
    const { updates } = JSON.parse(await this.text("POST", `/agents/${agent}/history`, { session }));
    return updates.flatMap(({ content }) => content ?? []).map(({ text }) => text).join("\n");
  }

  async start(agent, folder) {
    const { sessionId } = await this.#request(agent, "session/new", { cwd: folder, mcpServers: [] });
    return { agent, session: sessionId, folder };
  }

  /** Opens a chat that an earlier window had. */
  resume({ agent, session, folder }) {
    return this.#request(agent, "session/resume", { sessionId: session, cwd: folder, mcpServers: [], replayFrom: { type: "start" } });
  }

  prompt({ agent, session }, text) {
    return this.#request(agent, "session/prompt", { sessionId: session, prompt: [{ type: "text", text }] });
  }

  async text(method, path, body) {
    const stream = this.#send(method, path, body);
    let whole = "";
    for await (const piece of stream.setEncoding("utf8")) whole += piece;
    if (stream.status >= 300) throw new Error(`${method} ${path}: ${stream.status} ${whole}`);
    return whole;
  }

  #send(method, path, body) {
    const stream = this.#http.request({ ":method": method, ":path": path, "content-type": "application/json" });
    stream.on("response", (headers) => (stream.status = headers[":status"]));
    stream.setTimeout(ANSWER_LIMIT_MS, () => stream.destroy(new Error(`${method} ${path}: no answer`)));
    stream.end(body && JSON.stringify(body));
    return stream;
  }

  /** The agents answer in the live journal, not to the request that carries the message. */
  async #listen() {
    const stream = this.#send("GET", "/journal");
    stream.setTimeout(0);
    const { promise, resolve, reject } = Promise.withResolvers();
    stream.on("response", resolve);
    this.#process.once("exit", () => reject(new Error("circus agents connect ended before the journal opened")));
    const lines = createInterface({ input: stream });
    // The journal ends with the window or with the host. The lines pass its error on.
    lines.on("error", () => {});
    lines.on("line", (line) => {
      if (!line.startsWith("data:")) return;
      const { message } = JSON.parse(line.slice("data:".length));
      if (message && !message.method) this.#waiting.get(message.id)?.(message);
    });
    await promise;
  }

  async #request(agent, method, params) {
    const id = `check-${process.pid}-${(this.#lastId += 1)}`;
    const { promise, resolve, reject } = Promise.withResolvers();
    const limit = setTimeout(() => reject(new Error(`${agent} does not answer ${method}`)), ANSWER_LIMIT_MS);
    this.#waiting.set(id, resolve);
    try {
      await this.text("POST", `/agents/${agent}/messages`, { jsonrpc: "2.0", id, method, params });
      const { result, error } = await promise;
      if (error) throw new Error(`${agent} refuses ${method}: ${JSON.stringify(error)}`);
      return result;
    } finally {
      clearTimeout(limit);
      this.#waiting.delete(id);
    }
  }
}
