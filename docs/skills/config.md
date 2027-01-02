---
name: config
description: "The options of the core in its own file: the time limits of a wait, notes, the shell, the size and history of terminals, sleep and restart"
---

# The options of the core

They are in `{config}`, a TOML file. Without the file or an option, the default counts. A change applies to the next message
or terminal, and needs no restart. An error in the file stops the commands that need it, and they name the problem.

| Option | Default | What it does |
|---|---|---|
| `wait_timeout` | `180` | After how many seconds a wait returns with `timeout` |
| `notes` | `true` | With `false`, circus types nothing on its own: no news about programs to the agent that started them, and no `<circus>` around messages |
| `notes_quiet` | `3` | How many quiet seconds a note waits for |
| `draft_wait` | `60` | How many seconds an unfinished text of a person holds messages back. `0` keeps only a short pause |
| `shell` | the shell of the machine | The program of new terminals with its arguments, such as `["nu"]` |
| `headless` | `"200x120"` | The size of a terminal that nobody looks at, in columns and rows |
| `history_mb` | `5` | How much text above the screen each running terminal keeps, in MB |
| `detach_key` | `"ctrl+\\"` | The key that leaves `circus attach` |
| `sleep_after` | `900` | After how many idle seconds a kept terminal sleeps. `0` turns it off |
| `restore_screen` | `false` | Whether a kept program that was lost shows its last screen above the new one |
| `stable_after` | `30` | How many seconds a program that was started again must run until its failures are forgotten |
| `failed_after` | `10` | After how many failures in a row a restart counts as `failed`. The tries go on |
| `recovery_stagger_ms` | `750` | The milliseconds between two programs that start again |
| `machine_timeout` | `30` | How many seconds another machine has for an answer |
| `socket` | chosen by the system | Where the core listens. `HC_SOCKET` wins. It needs a restart of the core |
| `cloud_url` | the hosted service | The address of Herdr Cloud |

The settings of the app, of the agents and of the extensions are not here. See `circus --skill places`.

## Files

- `{config}`: these options. Edit the file with your own tools. The core and your user do the same.
