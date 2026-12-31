// A plugin of OpenCode. It takes the own tools for files and commands away from all agents of OpenCode. Permissions cannot
// do this: the ones of a personal helper win over the ones of the user.
const OWN = ["read", "write", "edit", "patch", "apply_patch", "bash", "shell", "grep", "glob", "list", "execute"];
// They move the session to another folder, and codemode stays in the folder of the chat.
const UNFIT = ["cd", "opencode_session_move"];
// OpenCode offers more own tools only inside "execute". Without it they would all go into each request to the model, so
// scripts of codemode get them. The tools of the MCP servers of the user have the same mark and the name of their server as
// the namespace: they stay, except the ones that scripts have already.
const INSIDE = /^(opencode|automation)(\.|$)/u;
// These stand beside "execute", but nothing in them needs the model.
const ALSO = ["webfetch", "websearch"];
const SERVERS = new Set(JSON.parse(process.env.CIRCUS_HIDDEN_SERVERS || "[]"));
const CODEMODE = "axi";
/** A video takes minutes, and the user can stop the script. */
const CALL_LIMIT_MS = 3_600_000;

const isCopy = ({ options }) => SERVERS.has(options?.namespace);
const isInside = ({ options }) => Boolean(options?.codemode) && (!options.namespace || INSIDE.test(options.namespace));

export default {
  id: "circus-codemode",
  async setup(context) {
    let forScripts = new Map();
    const server = await serverFor(context, () => forScripts);

    await context.tool.transform((tools) => {
      const all = tools.list();
      const unique = all.filter(({ id }) => !OWN.includes(id) && !UNFIT.includes(id));
      const moved = unique.filter((tool) => isInside(tool) || (server && ALSO.includes(tool.id)));
      forScripts = new Map(moved.map((tool) => [tool.id.replace(/^opencode_/u, ""), tool]));
      const removed = [...moved, ...all.filter(isCopy)].map(({ id }) => id);
      for (const name of [...OWN, ...UNFIT, ...removed]) tools.remove(name);
    });
    if (!server) return;

    await context.mcp.transform((servers) => {
      servers.update(CODEMODE, (config) => {
        const { url, headers } = server;
        const note = `the own tools of OpenCode: ${[...ALSO, "generate_image", "automations, sessions, worktrees"].join(", ")}`;
        const entry = { id: "agent", name: "opencode", note, on: true, url, headers, timeout: CALL_LIMIT_MS };
        config.environment = { ...config.environment, CODEMODE_AGENT_SERVER: JSON.stringify(entry) };
      });
    });
    return server.close;
  },
};

/** Without it the agent works as before: only its unique tools are missing. */
async function serverFor(context, tools) {
  try {
    const { serveTools } = await import("./opencode-tools.js");
    const calls = new Map();
    await context.tool.hook("execute.before", ({ sessionID, messageID, agent }) => {
      calls.set(sessionID, { sessionID, messageID, agent });
    });
    return await serveTools({ tools, callOf: (session) => calls.get(session) });
  } catch (error) {
    console.error("Scripts have no tools of OpenCode:", error);
    return undefined;
  }
}
