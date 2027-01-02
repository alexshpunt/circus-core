---
name: run
description: "Run a build, a test or a server without blocking yourself. Read, write to, wait for and clean up terminals, also those of others"
---

# Run programs and talk to terminals

`<t>` is an address such as `t7` or a name. A person in a terminal can leave it out and choose from a list.

## Run a program

Your own shell tool blocks you until a command ends: no messages, no reports. Run builds, test suites, deploys and servers in
a terminal of circus.

```sh
circus run --bg --rm --no-notify --name build cargo build --release
circus wait build
circus run --bg --name web bun dev
circus wait web --output ready
```

- `circus run` without `--bg` waits like a shell. After some minutes it returns, and the program runs on under the address
  that it prints. `circus run` and `circus wait` go on when the core restarts.
- A program ends with the terminal that started it. `--outlive-parent` keeps it.
- `circus exec <command>` runs a short command without a terminal and gives exactly its output and its exit code. On Windows, a
  line in quotes runs in cmd. For PowerShell: `circus exec powershell -NoProfile -Command "Get-Process | Select -First 3"`.

## Wait

- `circus wait <t>` returns when the terminal stops working or exits.
- `circus wait <t> --output ready` returns when it prints `ready`. It sees only what comes after its start, so use
  `circus read` first if the text may be there already.
- `circus wait --children any` returns with the next news of what you started with `circus run`, `--children all` when none of
  it works. You do not need it for helpers of `circus agents start`.

Use one wait in each tool call, and never sleep or a loop. Messages to you arrive only after your tool call ends. A wait that
returns with `timeout` is no failure: look, then wait again. With `message`, the message is your next input.

## Talk to any terminal

`circus ls` lists all terminals, also those of other agents and of your user. The same commands work for each of them:

```sh
circus read t5 --lines 200           # its screen and 200 lines above it
circus send t5 "Which port do you use?"   # types the text and presses enter
circus keys t5 ctrl+c                # presses keys: enter, esc, up, f5
circus interrupt t5                  # stops the current turn of an agent
circus attach t5                     # a person takes it over; ctrl+\ leaves it
```

- **An agent** gets your text as a message with your address, so it can answer with `circus send`. You are not its owner:
  ask it, and do not give it other work. If a message to you has `reach="circus send t3 ..."`, answer there.
- **A program** gets your text as if somebody typed it. Read the screen before and after.
- If a person has an unfinished text in the field, `circus send` waits. `--if idle` sends only to an agent that rests.
- `blocked` means that a person is needed. Read the question and ask your user. Do not answer a request for a permission
  yourself.
- In a script, name the sender: `circus send --from nightly <t> "..."`. Without it the text looks like one of the user.
- `circus put <t> <file>` sends a file next to a terminal, on its machine. `circus label <t> key=value` marks a terminal, and
  `circus ls --label key=value` finds it.

## Keep a terminal, sleep and restart

- `circus keep <t>`, or `circus run --keep`, brings a terminal back in its place after a crash or a reboot.
  `circus keep <t> -- <command>` sets the command that does it, such as `circus keep <t> -- claude --resume <id>`. Never put a
  secret into it. `--no-recover` forgets the command, `--off` ends the keeping.
- A kept terminal with such a command sleeps after 900 idle seconds. `circus sleep <t>` does it now. `circus wake <t>`,
  `circus send` or a note about its child wakes it. A child that runs prevents the sleep, and so does a process that
  left the terminal, such as one behind `nohup`. End what you no longer need.
- `circus restart <t>` runs the command again in place, also while the terminal is busy.
- `circus process <t> --pid <pid>` gives a token for one process. With `--token` it tells whether that process is in front.

## Clean up

- `circus kill <t>` ends the program, and `circus rm <t>` removes the finished terminal.
- A test that needs its own core uses its own `HC_SESSION` and scratch XDG folders.

## Other commands

| Command | What it does |
|---|---|
| `circus get <t>`, `circus ls --all` | Shows one terminal, lists the finished ones too |
| `circus file read <path>`, `circus file write <path>`, `circus file edit <path>` | A file here or on a machine |
| `circus templates` | Lists the programs with a name and a task |
| `circus events` | Follows all changes live |
| `circus server start`, `circus server stop`, `circus server status`, `circus server restart` | The core. A stop parks the kept terminals |
| `circus update` | Installs the latest release, `--version` at least this one, or a build with `--from` |
| `circus connect`, `circus schema` | The API over stdin and stdout, and its JSON Schema, for programs |
| `circus --version`, `circus --licenses` | The version, and the licenses of what circus includes |

`circus` alone lets a person choose a terminal and attach to it.
