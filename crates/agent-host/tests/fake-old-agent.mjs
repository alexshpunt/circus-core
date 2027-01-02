#!/usr/bin/env node
// An agent of ACP v1 from before the config options. It repeats the version of the client, as some agents do, gives its
// messages no ID and cannot load a former session. With "resume" it can go on with one. "needs-key" wants a variable,
// and "needs-login" a login in each process.
import { createInterface } from "node:readline";

const resumes = process.argv.includes("resume");
if (process.argv.includes("needs-key") && process.env.OLD_AGENT_KEY !== "secret") {
  console.error("OLD_AGENT_KEY is missing");
  process.exit(1);
}
let isIn = !process.argv.includes("needs-login");
const say = (message) => process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);
const update = (sessionId, sessionUpdate, rest) => say({ method: "session/update", params: { sessionId, update: { sessionUpdate, ...rest } } });
const text = (words) => ({ content: { type: "text", text: words } });
const MODES = { currentModeId: "ask", availableModes: [{ id: "ask", name: "Ask" }, { id: "code", name: "Code" }] };
const MODELS = { currentModelId: "small", availableModels: [{ modelId: "small", name: "Small" }, { modelId: "big", name: "Big" }] };
const refuse = (id, method) => say({ id, error: { code: -32601, message: `no ${method}` } });

console.log("Welcome to the old agent");
createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method, params } = JSON.parse(line);
  if (method === "initialize") {
    const sessionCapabilities = resumes ? { resume: {} } : {};
    say({ id, result: { protocolVersion: params.protocolVersion, agentInfo: { name: "old", version: "0.9" }, agentCapabilities: { sessionCapabilities } } });
  } else if (method === "authenticate" && params.methodId === "browser") {
    isIn = true;
    say({ id, result: {} });
  } else if (method === "session/new" && !isIn) {
    say({ id, error: { code: -32000, message: "Authentication required", data: { message: "Run old-agent login" } } });
  } else if (method === "session/new") say({ id, result: { sessionId: "old_1", modes: MODES, models: MODELS } });
  else if (method === "session/resume" && resumes) say({ id, result: { modes: MODES, models: MODELS } });
  else if (method === "session/set_mode") {
    say({ id, result: {} });
  } else if (method === "session/set_model") say({ id, result: {} });
  else if (method === "session/prompt") {
    const { sessionId } = params;
    update(sessionId, "agent_thought_chunk", text("Hm"));
    update(sessionId, "agent_message_chunk", text("One "));
    update(sessionId, "agent_message_chunk", text("answer"));
    update(sessionId, "current_mode_update", { currentModeId: "code" });
    update(sessionId, "tool_call", { toolCallId: "1", title: "Look", kind: "read", status: "completed" });
    update(sessionId, "agent_message_chunk", text("Another"));
    say({ id, result: { stopReason: "end_turn" } });
  } else if (id !== undefined) refuse(id, method);
});
