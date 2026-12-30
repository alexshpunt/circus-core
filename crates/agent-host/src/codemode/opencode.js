// A plugin of OpenCode. It takes the own tools for files and commands away from all agents of OpenCode. Permissions cannot
// do this: the ones of a personal helper win over the ones of the user.
const OWN = ["read", "write", "edit", "patch", "apply_patch", "bash", "shell", "grep", "glob", "list", "execute"];

export default {
  id: "circus-codemode",
  async setup(context) {
    await context.tool.transform((tools) => {
      for (const name of OWN) tools.remove(name);
    });
  },
};
