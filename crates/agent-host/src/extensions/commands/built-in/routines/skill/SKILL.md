---
name: routines
description: "Work that a clown does at set times, each run in a chat of its own"
---

# Routines

Only a clown, a permanent agent of your user, has routines. Each run is a chat of its own.

```sh
circus routines ls
circus routines new "Morning mail" "Read the new mail and tell what needs an answer." --at 08:30 --days weekdays
circus routines new "Watch the shop" "Check that the shop answers." --every 2h
circus routines run "Morning mail"               # starts it now
```

- The task must have all that a run needs: a run does not know your conversation.
- `circus routines edit <name>` changes one, and `circus routines rm <name>` deletes it.
- `circus routines off <name>` lets it rest, and `circus routines on <name>` lets it start by itself again.

In a run:

- `circus routines important` tells that your user must see the result soon.
- `circus routines failed <reason>` tells that you cannot do the task.

## Files

- `{agents}/work.sqlite`: the routines. Change them only with the commands.
