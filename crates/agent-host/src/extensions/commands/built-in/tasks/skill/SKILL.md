---
name: tasks
description: "Find, make, take and finish tasks, keep the State and the steps of your work, milestones, and the copy in Linear"
---

# Tasks and steps

Circus keeps the tasks of each project and the steps of your work. They outlive a compaction, a restart and you.

```sh
circus tasks ls                                  # the open tasks of your project
circus tasks search login                        # also finished ones
circus tasks new "Fix the login" --priority high --description "..." --take
circus tasks show                                # your task: its texts, steps and log, and in `spent` its time, tokens and cost
circus tasks edit CIR-1 --state "..." --version 17   # the version is from `circus tasks show`
circus todo add "Find the cause" "Fix it" "Test"
circus todo start 1
circus todo done 1
```

The app adds the commands that take and finish a task: `circus work --task CIR-1` and
`circus work done --verification "All tests pass"`.

## Tasks

- You have one task at most, and a task has one chat at most. If the chat of a task is closed or its agent crashes, the task
  is free again with its State and steps, and another agent goes on with it.
- After a compaction Circus sends you your task by itself.
- State holds only facts, such as the branch, what runs and what to clean up. It takes no line with `[ ]` or `[x]`: the steps
  are in `circus todo`.
- `circus tasks edit` replaces a text only with the version that you read, so nobody loses what another one wrote. With
  `--append` it adds to the text and needs no version. It also changes several tasks at once:
  `circus tasks edit CIR-2 CIR-3 --milestone Beta --parent CIR-1`.
- `circus tasks note <number> <text>` adds to the log of a task.
- `circus tasks leave` lets your task go.
- You need not take a task to end it. `circus tasks cancel CIR-2 CIR-3 --reason "..."` ends tasks without a result, and
  without a number it ends yours. `circus tasks edit CIR-2 --status done --verification "..."` is for work that is done already,
  and `--status next` or `backlog` opens a task again. Only a task that another chat works on stays with that chat.
- A helper without a task reads the one of its owner with `circus tasks show`. It takes a task only if you give it one: write
  "take SHO-7" into its message.

## Steps

- `circus todo` shows them. `circus todo edit <step> <text>` and `circus todo rm <steps>` change them.
- Without a task the steps belong to your chat. They move into the task that you take.
- `circus todo clear` removes the finished steps. They also go when all are done and you add new ones. The log of the task keeps
  their texts.

## Milestones and parts

- A milestone is a goal of the project with a number of finished tasks: `circus tasks milestone ls`,
  `circus tasks milestone show <name>`, `circus tasks milestone new <name>`, `circus tasks milestone edit <name>` and
  `circus tasks milestone rm <name>`.
- A large task has parts, each with `--parent`. A part without a milestone counts for the one of its parent. `none` takes a task
  out of both.

## Linear

- `circus tasks import <project>` brings the tasks of a Linear project once, when your user asks for it. Work with them only here
  from then on. `--project` also takes the ID of a Linear project that was brought here.
- `circus tasks copy on` gives Linear a copy, every 30 minutes. Turn it on only when your user wants it. `circus tasks copy now`
  sends the changes at once, and `circus tasks copy` shows the last round.
- `circus tasks restore <file>` brings the texts of tasks from an earlier tool.

## Files

- `{agents}/work.sqlite`: the tasks, steps and instructions. Change it only with the commands.
- `{agents}/work-backups`: copies of it.
