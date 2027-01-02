---
name: helpers
description: "Give work to another agent, such as Claude Code, Codex, OpenCode or Pi, get its answer as a message, correct it and close it"
---

# Start helpers

For claude, codex, opencode and pi use `circus agents start`, also for the agents that your user added in
`{circus}/agents.json` or with an extension. Each helper is a chat that your user sees too. Your user can describe kinds of
helpers: read `circus agents profiles` first. If a description fits the task, start with that profile, also when you would
choose another model. If none fits, name the options yourself.

```sh
circus agents profiles
circus agents start --title "Review of x.rs" --profile Reviewer "Review src/x.rs for bugs. Read-only. End with the list of bugs."
circus agents start --title "Failing tests" --agent codex --effort low --cwd /srv/app "Run the tests and tell me what fails."
circus agents start --title "Restarts" --on vps --cwd /srv/app "Find out why the service restarts."   # on another machine
circus agents start --title "Documents" --fork "Write the documents for what we just built."   # knows your whole conversation
```

Give each helper a `--title`: a few words, with the number of its task if there is one. Your user finds its chat by it.

## The life of a helper

1. **Start it.** Without `--fork` it knows nothing of your conversation, so the task must have all that it needs: what to do,
   where, and what its last answer must say.
2. **Go on with your own work, or end your turn.** Do not wait for it, do not poll it, and do not ask it to report. When it
   stops, its last answer comes to you as a message and starts your next turn. While it only waits for its own helpers or
   programs, you hear nothing. If you are the helper and leave a program that runs on, such as a server, write
   `Status: done` on a line of your last answer.
3. **Answer or correct it** with `circus send <t> "..."`. An answer that was cut is whole in `circus agents last <t>`, and the
   conversation is in `circus read <t>`. `circus interrupt <t>` stops its current turn.
4. **Close it** with `circus agents close <t>` as soon as you checked its result and need nothing more from it. This ends its
   own helpers too and takes the chats away from your user's list. `circus kill` leaves them there. Before you finish your
   own work, look for helpers that you left.

On another machine (`circus machine ls`) a helper lives in the same way, and its address has the name of the machine:
`circus send vps/t5 "..."`. `--cwd` is a folder there, and without it the helper works in the home folder. The profiles of your
user count there too. The helper sees the files of that machine only, but it has the tasks, the memory and the history of
your project. `--fork` does not work there.

## Several helpers

- They work at the same time. Give each one that changes files an area of its own, such as a folder or a worktree.
- The result of one can be the task of the next one. To compare opinions, give the same task to different agents.
- A helper can start helpers of its own. Tell it in its task if it must not.

## Owners

- `circus agents claim <t>` makes an agent that runs already your helper. Then its stops come to you.
  `circus agents release <t>` ends that, and the agent works on.
- If a person talks with your helper, leave it alone. Its stops come back to you after `circus agents give-back <t>`.
- Helpers that you started end with you, but their chats stay in the list.

## An agent without a chat

`circus agents start` works for the agents above. Start another agent program or a template of `circus templates` as a
program. Your user sees it only as a terminal.

```sh
circus run --bg --name review reviewer "Review src/x.rs for bugs. Read-only."   # a template with its task
```

You get a message when it finishes a turn, asks something, fails or exits. Read its result with `circus read <t>`. End it with
`circus kill <t>` and `circus rm <t>`. Never use the one-shot print mode of an agent: then nobody can talk to it. Start Codex
as `codex --no-daemon`. If circus says that the task was not sent, read the terminal first, because a dialog may be open.

`circus agents connect` is the connection for windows that show chats. It is not for you.

## Files

- `{settings}`, key `profiles`: the kinds of helpers. Your user edits them in Settings.
