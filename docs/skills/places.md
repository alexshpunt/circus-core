---
name: places
description: "All files and folders of Circus with their real paths: what is in each, which command changes it, and what only your user can change"
---

# The files of Circus

These are the real paths on this machine. Change a file with its command, if there is one: a command checks the value, and
your user sees the change. Never change a database or a file with a key.

## Settings

| File | What it has | How to change it |
|---|---|---|
| `{config}` | The options of the core, such as `wait_timeout` | Edit it, see `circus --skill config` |
| `{settings}` | What counts for the agents of this machine: `summaries`, `instructions`, `extensions_off`, `profiles`, `provider_limits`, `codemode_agents`, `agents_read`, `memory_recall`, `memory_model`, `agent_options` | Your user uses Settings. An edit counts from the next use. A file with a mistake changes nothing, and `{log}` tells why |
| `{circus}` | The settings and data of the extensions, in the home of your user | See the parts about the files of each extension below |

The app keeps its own settings, such as its colors, in the window and not in a file. If the app is open, `circus settings` lists
them and changes them.

## Your own additions

- `{extensions}/<name>/core.ts`: a command of your own, see `circus --skill extensions`.
- `{extensions}/<name>/skill/SKILL.md`: the skill of that extension.

## State and logs

| Place | What it has |
|---|---|
| `{state}` | All that the core keeps. It belongs to the core: do not change it |
| `{log}` | The log of the agents and the extensions. Look here when a command of an extension or a chat fails |
| `{state}/core.log`, `{state}/holder.log` | The logs of the core and of the program that holds the terminals |
| `{state}/terminals.json` | The terminals |
| `{agents}` | All that Circus keeps for the chats |
| `{agents}/list.sqlite`, `{agents}/list-backups` | The list of the chats, and copies of it |
| `{agents}/brought`, `{agents}/built-in` | The extensions of the app and of the core. Circus writes them again, so a change is lost |
| `{agents}/packages` | What extensions installed on this machine |
| `{agents}/recordings` | The sound of spoken messages |
| `{agents}/journal`, `{agents}/sessions` | What runs now. Do not touch it |
