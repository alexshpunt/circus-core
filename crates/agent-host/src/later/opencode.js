// A plugin of OpenCode. It adds the records that came later than their message to the result of a tool. The host does not
// show them.
import { laterRecords } from "../circus-records.js";

export default {
  id: "circus-records",
  async setup(context) {
    await context.tool.hook("execute.after", async (event) => {
      if (event.status !== "completed") return;
      const text = await laterRecords("opencode", event.sessionID);
      if (text) event.result.content = [...(event.result.content ?? []), { type: "text", text }];
    });
  },
};
