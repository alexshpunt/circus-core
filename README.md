# Circus Core

Circus Core is the core of Circus, a desktop app for coding agents. Its command is `circus`.

It began as a fork of [Herdr Core](https://github.com/herdrdev/herdr-core) and still takes its updates.

| From Herdr Core | Made for Circus |
| --- | --- |
| Terminals that stay alive, and their screens | Chats with Pi, Codex, Claude Code and OpenCode ([agent host](crates/agent-host/README.md)) |
| Work on other machines | Helpers, tasks, memory and the history of the chats |
| The protocol between the core and its clients | [Extensions](docs/extensions.md) that add commands |
| Notes between agents | The manual for agents, and recovery commands for kept terminals |

More than half of the Rust code is from Circus. [The fork](docs/FORK.md) describes each difference.
The program file is `circus-core`, so Circus Core works beside an original Herdr Core. The variables still begin with `HC_`: running cores and the updates of Herdr Core need these names.
The licence and the notices of Herdr Core stay in force.

`circus` runs programs and coding agents in terminals that stay alive after you leave.
Agents can start other agents, send them work, and hear back; you can attach to any terminal and take over.

Core draws nothing. Use it from your shell, an agent, or your own app.

## Install

macOS and Linux:

```sh
curl -fsSL https://github.com/alexshpunt/circus-core/releases/latest/download/fork-install.sh | sh
```

Windows (PowerShell):

```powershell
powershell -c "irm https://github.com/alexshpunt/circus-core/releases/latest/download/fork-install.ps1 | iex"
```

Builds are available for macOS on Apple silicon and Intel, and for Linux and Windows on x86_64. Linux builds need glibc 2.35 or later.
On other processors, build it from source. On Windows, templates and quoted shell commands need `sh` on PATH, such as Git for Windows provides.

Run `circus update` to update. Running terminals keep running.
When a command or app starts a stopped core, Linux and macOS load exports from
your non-interactive login shell, including macOS `.zprofile` settings. Login
PATH takes precedence. Directories available only in the calling shell are
appended. Starts through systemd or launchd also keep settings from the user
service manager, with login exports taking precedence. On Windows, programs
use the user and system environment, including PATH.

When an SSH or `--via` connection starts a stopped core, it also keeps variables
set on the remote side of that connection. Login exports on Linux and macOS
and user and system settings on Windows take precedence. Reconnecting leaves
the running core's environment alone. After a crash, the recovered core may
lack connection variables until you stop it and reconnect.
Use separate sessions for connections with different credentials.

Updates and `circus server restart` keep the running core's environment.
Use `circus server start` for a stopped core or `circus server restart --fresh` to
adopt the environment of a shell outside Herdr.
An update that starts the replacement implicitly without a saved environment
uses the platform defaults.

If saving fails, the restart still goes ahead using the start rules above.
Saved settings expire after three minutes and cannot carry over to another boot
on Linux or macOS. On Windows, a restart cut short by a fast reboot can reuse them
once. A plain SIGTERM keeps terminals and screens, but does not save settings.
The new launcher still chooses the session's location and, on macOS, whether it
starts from SSH or launchd.

See [security](docs/security.md) for the trust and signing details.

## Run it and come back

```sh
circus run cargo test                  # stream output and wait for it
circus run --bg --name web bun dev     # start it and return
circus ls                             # see live terminals
circus attach web                     # take over; Ctrl+\ detaches
circus read web --lines 100            # read without attaching
```

Closing your viewer does not end the program.
A waiting run checks in after 180 seconds by default, leaving the program running.
It prints the terminal's address so you can read it or wait again.

For a terminal you want to keep even if its program is lost, use `circus run --keep`.
Recovery starts a fresh shell, never reruns the task.
A normal exit or an explicit kill still ends it.

To bring the program back instead, give the terminal a recovery command:
`circus keep <t> -- <argv>`. After every loss (a reboot, a Core crash, a lost holder) the core runs it again, never
a shell in its place, and keeps it until you replace or forget it (`--no-recover`, `--off`). If it fails or dies
at once, the core retries it with growing delays (1.5 s up to 60 s) and shows the error in `circus get`.

To show a lost kept program's last saved screen above the new shell, set
`restore_screen = true` in the same config.toml described below. It defaults
to false. Changes apply at the next recovery. A divider marks where the old
program ended; on Windows its screen is in history. `circus read` includes that
old output, so scripts reading it can match text from the lost program. Each saved screen
is consumed or discarded once, even with the setting off. A power cut that
saves nothing starts blank.

## Default shell

With no program, `circus run --bg` starts the machine's shell: `$SHELL` (or
`/bin/sh`) on Unix, PowerShell 7 on Windows if available, else Windows PowerShell.
Override it in `~/.config/circus-core/config.toml` (Windows:
`%APPDATA%\circus-core\config.toml`, or `$XDG_CONFIG_HOME/circus-core/config.toml`
when set):

```toml
shell = ["nu"]
# Windows Git Bash (literal strings keep backslashes):
# shell = ['C:\Program Files\Git\bin\bash.exe', '--login', '-i']
```

The list is an executable followed by separate arguments, without extra path
quoting. It must contain a nonempty executable. Changes apply to the next new
shell or `keep` recovery, including recovery after a restart; no restart is
needed. Running terminals, explicit programs, and quoted command lines keep
their behavior. A bad setting reports a config error; a shell that cannot start
reports `spawn_failed`. Recovery stays pending and retries, with errors in
`core.log` (config) or `holder.log` (spawn); it never silently falls back to another shell.

## Draft wait

Sends and parent notes wait for you to send or clear an unfinished draft,
up to 60 seconds after your last key. In the same config.toml:

```toml
notes_quiet = 3 # seconds of quiet before a parent note
draft_wait = 60 # seconds a draft holds sends and notes; 0 keeps only the quiet pause
```

Both settings apply to the next delivery without restarting the core. Values must
be finite seconds that fit in a duration (a negative value means 0). If the config is invalid,
delivery uses defaults and logs the config error once in `core.log`.
Reverse sends allow at least the default 60-second draft hold.
A parent configured above 60 seconds can still outwait a child configured below
that parent's limit and cause its reverse send to time out.

## Agents run agents

Give an agent `circus --skill`. It prints a short overview, and `circus --skill <name>` tells all about one subject, such as how to delegate, wait, report back, and clean up.

[Templates](docs/templates.md) give an agent a command and a role.
After saving the reviewer example from that page:

```sh
circus templates
circus run --bg --name review reviewer "Review src/x.rs. Read-only."
circus send review "Focus on the error path."
circus read review --lines 100
```

Agents started inside a circus terminal become its children.
They can report back with `circus send` and wait for their children with `circus wait --children all`.
The parent gets notes when a child needs attention or ends.
Children end with their parent unless started with `--outlive-parent`.
On Unix, ending a terminal hangs up its program and foreground job, rather than
hunting down detached programs. Programs deliberately detached with `nohup` or
`setsid` can keep running, including background servers (their ports stay busy).
An unexpected holder loss still uses inherited cleanup tokens to end abandoned
programs, including detached ones. Windows keeps its job-object cleanup.
Terminals kept alive through an update retain their old holder's behavior until
recreated.

## Every machine

```sh
circus machine add my-ssh-host --name box
circus run --on box --cwd /srv/app cargo test
circus attach box/t3
```

Use the address returned by your run, not the example's `box/t3`.
Programs and files stay on that machine. Your local core brings its terminals into the same list.
[Machines](docs/machines.md) covers SSH, custom connections, remote files, and reconnecting.

## Status comes from the program

An agent can say it is working, done, blocked, or in error through OSC 7501, the Program Status Protocol.
Core stores what it reports. It does not guess from screen text or recognize agent brands.
A program that does not report status has none.

Use `circus get review` for a snapshot or `circus events` to follow changes.

## Build your own client

`circus schema` prints the request/response API as OpenRPC with JSON Schema.
[The API docs](schema/README.md) cover connecting, terminal streams, events, and status.
Use `circus connect` to carry the protocol over stdin and stdout, including through SSH.

## Docs

- [Commands](docs/circus-commands.md): generated from the binary's help.
- [Machines](docs/machines.md): work across machines.
- [Templates](docs/templates.md): reusable agent roles.
- [Extensions](docs/extensions.md): add a command of your own in TypeScript.
- [Security](docs/security.md): access, state, and updates.
- [API](schema/README.md): build a client.

`circus --skill` prints the overview, for people and for agents. The skills in its list name every command.
For the options of a command, use its help, such as `circus run --help`.

## Build from source

You need Rust, Zig 0.16, and just. CI pins the Rust version in [.github/workflows/ci.yml](.github/workflows/ci.yml).

```sh
git submodule update --init --depth 1
cargo build --locked -p herdr-core
just check
```

`just install` installs this checkout and restarts your core. Running terminals keep running. A running core keeps its environment; if none is running, the one it starts gets only the login's own variables (PATH, HOME, USER, SHELL, locale, SSH agent and markers, display, session paths; see `scripts/restart-core.sh`), never the rest of the build shell's.

`just docs` refreshes the command reference. `just docs-check` checks it and the examples; CI runs the same tests.

See [CONTRIBUTING.md](CONTRIBUTING.md) for contributor setup and checks.

License: [Apache-2.0](LICENSE). `circus --licenses` prints the included third-party licenses.
After a dependency change, regenerate them with `just notices`.
