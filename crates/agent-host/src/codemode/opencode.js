// A plugin of OpenCode. It takes the own tools for files and commands away from all agents of OpenCode. Permissions cannot
// do this: the ones of a personal helper win over the ones of the user.
const OWN = ["read", "write", "edit", "patch", "apply_patch", "bash", "shell", "grep", "glob", "list", "execute"];
// OpenCode offers more own tools only inside "execute". Without it they would all go into each request to the model. The
// tools of the MCP servers of the user have the same mark and the name of their server as the namespace: they stay, except
// the ones that scripts have already.
const HIDDEN = /^(opencode|automation)(\.|$)/u;
const SERVERS = new Set(JSON.parse(process.env.CIRCUS_HIDDEN_SERVERS || "[]"));
const isCopy = ({ options }) => SERVERS.has(options?.namespace);
const hidden = ({ options }) => Boolean(options?.codemode) && (!options.namespace || HIDDEN.test(options.namespace));

export default {
  id: "circus-codemode",
  async setup(context) {
    await context.tool.transform((tools) => {
      const inside = tools.list().filter((tool) => hidden(tool) || isCopy(tool)).map((tool) => tool.id);
      for (const name of [...OWN, ...inside]) tools.remove(name);
    });
  },
};
