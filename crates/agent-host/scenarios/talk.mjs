// One conversation with one agent, in ACP v2.
import { randomUUID } from "node:crypto";

export const text = (value) => [{ type: "text", text: value }];

export const updateOf = (line) => line.message?.params?.update;

export class Talk {
  sessionId;
  /** Decides the answer to a permission: allow_once or reject_once. Without it, the permission stays unanswered. */
  permission = "allow_once";

  constructor(host, agent, folder) {
    this.host = host;
    this.agent = agent.id;
    this.profile = agent;
    this.folder = folder;
  }

  async request(method, params) {
    const id = randomUUID();
    await this.host.send(this.agent, { id, method, params });
    return id;
  }

  async answer(id) {
    const line = await this.host.until(
      "answer",
      (line) => line.direction === "from_agent" && line.message?.id === id && !line.message.method,
    );
    return { seq: line.seq, ...line.message };
  }

  async call(method, params = {}) {
    return this.answer(await this.request(method, params));
  }

  notify(method, params) {
    return this.host.send(this.agent, { method, params });
  }

  async open() {
    const opened = await this.call("session/new", { cwd: this.folder, mcpServers: [] });
    if (opened.error) throw new Error(`session/new: ${JSON.stringify(opened.error)}`);
    this.sessionId = opened.result.sessionId;
    for (const [configId, value] of Object.entries(this.profile.options)) await this.set(configId, value);
  }

  /** Opens the session again with its conversation. */
  resume() {
    const { sessionId, folder: cwd } = this;
    return this.call("session/resume", { sessionId, cwd, mcpServers: [], replayFrom: { type: "start" } });
  }

  /** What the interface shows of the last answer, made only from the lines after `after`. */
  lastAnswer(after) {
    const answers = new Map();
    for (const line of this.host.lines) {
      if (line.seq <= after || line.message?.params?.sessionId !== this.sessionId) continue;
      const { sessionUpdate, messageId, content } = updateOf(line) ?? {};
      if (sessionUpdate === "agent_message" && content) {
        // A replay tells the older answers after the new one, and then the new one again.
        answers.delete(messageId);
        answers.set(messageId, content.map((block) => block.text).join(""));
      }
      if (sessionUpdate === "agent_message_chunk") answers.set(messageId, (answers.get(messageId) ?? "") + content.text);
    }
    return [...answers.values()].at(-1) ?? "";
  }

  set(configId, value) {
    return this.call("session/set_config_option", { sessionId: this.sessionId, configId, type: "id", value });
  }

  /** Sends a message without waiting for the end of the work. */
  prompt(content, more = {}) {
    const prompt = typeof content === "string" ? text(content) : content;
    return this.request("session/prompt", { sessionId: this.sessionId, prompt, ...more });
  }

  /** Sends a message and waits until the agent is idle again. */
  async turn(content, more) {
    const id = await this.prompt(content, more);
    const accepted = await this.answer(id);
    if (!accepted.error) await this.idle(accepted.seq);
    return accepted;
  }

  update(what, after, test = () => true) {
    return this.host.until(
      what,
      (line) =>
        line.seq > after &&
        line.message?.params?.sessionId === this.sessionId &&
        updateOf(line)?.sessionUpdate === what &&
        test(updateOf(line)),
    );
  }

  idle(after) {
    return this.update("state_update", after, (update) => update.state === "idle");
  }

  /** Answers every question of the agent, as a user who takes the first choice after `thinks` seconds. */
  async answerQuestions() {
    for (let after = 0; ; ) {
      const line = await this.host.until(
        "question",
        (line) => line.seq > after && line.direction === "from_agent" && line.message?.method && line.message.id != null,
        24 * 3600,
      );
      after = line.seq;
      const { id, method, params } = line.message;
      if (method === "session/request_permission") {
        if (!this.permission) continue;
        const option = params.options.find(({ kind }) => kind === this.permission) ?? params.options[0];
        const outcome = { outcome: "selected", optionId: option.optionId };
        await this.host.send(this.agent, { id, result: { outcome } });
      } else if (method === "elicitation/create") {
        await new Promise((resolve) => setTimeout(resolve, 1000 * (this.thinks ?? 0)));
        await this.host.send(this.agent, { id, result: { action: "accept", content: filled(params.requestedSchema) } });
      } else {
        await this.host.send(this.agent, { id, error: { code: -32601, message: "Not supported" } });
      }
    }
  }
}

function filled(schema) {
  const fields = Object.entries(schema?.properties ?? {});
  // OpenCode requires no field, because each question has a second one for an own answer.
  const required = new Set(schema?.required?.length ? schema.required : fields.slice(0, 1).map(([name]) => name));
  return Object.fromEntries(fields.filter(([name]) => required.has(name)).map(([name, field]) => [name, first(field)]));
}

function first(field) {
  if (field.type === "boolean") return true;
  if (field.type === "integer" || field.type === "number") return field.minimum ?? 1;
  if (field.type === "array") return [choice(field.items ?? {})];
  return choice(field);
}

const choice = (field) => (field.oneOf ?? field.anyOf)?.[0].const ?? field.enum?.[0] ?? "blue";
