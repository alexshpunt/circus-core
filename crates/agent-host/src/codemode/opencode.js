// A plugin of OpenCode. It takes the own tools for files and commands away from all agents of OpenCode. Permissions cannot
// do this: the ones of a personal helper win over the ones of the user.
const OWN = ["read", "write", "edit", "patch", "apply_patch", "bash", "shell", "grep", "glob", "list", "execute"];
// OpenCode offers more own tools only inside "execute". Without it they would all go into each request to the model. The
// tools of the MCP servers of the user have the same mark and the name of their server as the namespace: they stay.
const HIDDEN = /^(opencode|automation)(\.|$)/u;
const hidden = ({ options }) => Boolean(options?.codemode) && (!options.namespace || HIDDEN.test(options.namespace));

export default {
  id: "circus-codemode",
  async setup(context) {
    await context.tool.transform((tools) => {
      const inside = tools.list().filter(hidden).map((tool) => tool.id);
      for (const name of [...OWN, ...inside]) tools.remove(name);
    });
  },
};
