// What differs between the agents before a scenario starts. Only cheap models. `compactsEarly`: files of a project in which
// the agent compacts after few steps. `compactsOnlyLong`: it refuses to compact a short conversation.
export const agents = {
  codex: {
    id: "codex",
    options: { model: "gpt-5.6-luna", reasoning_effort: "low" },
    otherModel: "gpt-6-luna",
    asksFirst: ["mode", "read-only"],
    works: ["mode", "agent"],
    // The sandbox of the other modes lets no program start a terminal of the core.
    startsTerminals: ["mode", "agent-full-access"],
    // Codex has its tool for questions only in the plan mode.
    asksQuestions: ["collaboration_mode", "plan"],
    endsQuestions: ["collaboration_mode", "default"],
    compactsEarly: { ".codex/config.toml": "model_auto_compact_token_limit = 40000\n" },
  },
  claude: {
    id: "claude",
    options: { model: "haiku", mode: "acceptEdits" },
    otherModel: "sonnet",
    asksFirst: ["mode", "default"],
    works: ["mode", "acceptEdits"],
    compactsEarly: { ".claude/settings.json": JSON.stringify({ env: { CLAUDE_CODE_AUTO_COMPACT_WINDOW: "100000", CLAUDE_AUTOCOMPACT_PCT_OVERRIDE: "60" } }) },
  },
  pi: {
    id: "pi",
    options: { model: "openai-codex/gpt-5.6-luna", thinking: "low" },
    otherModel: "opencode-go/deepseek-v4.1-flash",
    compactsOnlyLong: true,
    compactsEarly: { ".pi/settings.json": JSON.stringify({ compaction: { reserveTokens: 258000, keepRecentTokens: 3000 } }) },
  },
  opencode: {
    id: "opencode",
    // The model decides which efforts exist, so it comes first.
    options: { model: "github-copilot/gpt-5.6-luna", effort: "low" },
    otherModel: "github-copilot/gpt-6-luna",
    // OpenCode takes its permissions only from its settings, so it asks in every scenario.
    files: { "opencode.json": JSON.stringify({ permission: { edit: "ask" } }) },
    asksAlways: true,
    compactsEarly: { "opencode.json": JSON.stringify({ permission: { edit: "ask" }, compaction: { background: false, buffer: "98%", keep: { tokens: 2000 } } }) },
  },
};
