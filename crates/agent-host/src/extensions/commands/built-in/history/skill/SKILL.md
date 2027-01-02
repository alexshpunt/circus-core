---
name: history
description: "Find what you or another agent found, decided or did before, in all chats and also before a compaction"
---

# The history of the chats

After a compaction you do not know what you did, and another agent may have solved your problem already. So search before you
repeat work.

```sh
circus history search port 5432 --own            # only your own chat, also what a compaction took out of your context
circus history search port 5432                  # all chats that your user lets you read
circus history show <id>                         # a result whole, with the steps around it
```

- All words have to be in the same place, so take few and exact ones, such as an error text or a file name.
- In an answer, `[words](#step-<id>)` is a link to a step.
- `circus history prompt [agent/chat]` shows which system prompt, tools and skills a chat had, and what changed.

## Files

- `{agents}/history.sqlite`: all chats. Read it only with the commands.
- `{settings}`, key `agents_read`: which chats an agent finds. Only your user changes it, in Settings.
