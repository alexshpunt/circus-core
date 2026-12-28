// Done: an agent tells that it finished the task of its user. It also stops to wait for a build, a check or a helper,
// and only the agent itself knows the difference. The agent host keeps the mark, and Circus lights up the chat.

type Context = { terminal: string | null };
type Command = {
  description: string;
  options: Record<string, never>;
  run(args: object, context: Context): Promise<{ text: string; json: object }>;
};
type Core = {
  addCommand(usage: string, command: Command): void;
  host<Result>(method: string, path: string, body?: object): Promise<Result>;
  ownAgent(context: Context): Promise<string | null>;
};
type Chat = { agent: string; session: string };

export default function done(core: Core) {
  core.addCommand("agents done", {
    description:
      "Tell your user that the task is finished: your chat lights up when you stop. " +
      "Leave it out when you stop only to wait",
    options: {},
    async run(_args, context) {
      const terminal = await core.ownAgent(context);
      const chat = await core.host<Chat>("POST", "/chats/done", { terminal: terminal ?? "" });
      return { text: "Your chat lights up as done when you stop", json: chat };
    },
  });
}
