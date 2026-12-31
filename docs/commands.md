# Commands

Generated from the built binary's help. Do not edit by hand.
Run `just docs` to refresh it and `just docs-check` to check it.

[Start here](../README.md) for a short tour.

## hc

```text
herdr-core: a terminal runtime for coding agents

Usage: hc [OPTIONS] [COMMAND]

Commands:
  run        Start a program, or a template by name with its task: hc run reviewer "review src/x.rs"
  ls         List live terminals
  get        Show one terminal
  process    Register or observe a terminal process instance
  kill       End a terminal's program (hangup, then escalate)
  rm         Remove a finished terminal
  label      Set labels (key=value; key= removes)
  keep       Keep a live terminal after loss (--off disables)
  sleep      Put an eligible terminal to sleep, keeping its screen and record
  wake       Wake a sleeping terminal with its recovery command
  restart    Restart a kept terminal in place with its recovery command
  send       Paste text into a terminal and press Enter (waits for a person's unfinished draft)
  wait       Wait for your children (--children any) or one terminal; a message to you also ends it
  keys       Press named keys (enter, esc, up, ctrl+c, alt+x, f5, a...)
  interrupt  Press the stop key and report what happened
  attach     Put this terminal on a core terminal (detach: ctrl+\)
  read       Print a terminal's screen and history
  put        Send a local file beside a terminal (on its machine); prints where it landed
  exec       Run one program without a terminal, here or on a machine: exactly what it wrote, and its exit code
  stream     Stream binary stdin, stdout and stderr through Herdr Network
  forward    Forward a local loopback port to a Herdr Network machine
  file       Read, write or edit a file here or on a machine: an agent's hands there
  server     Start, stop or inspect the core
  machine    Other machines
  events     Follow fact changes as they happen (one JSON line each when piped)
  templates  Templates you can run by name (~/.config/herdr-core/templates)
  update     Swap this hc for another build and restart (terminals keep running)
  schema     Every API method with its JSON Schema, for app builders
  connect    Speak the protocol over stdin/stdout (`ssh box hc connect`)
  agents     The agent host: chats with agents, for windows that show them
  help       Print this message or the help of the given subcommand(s)

Options:
      --json     JSON output even in a terminal
  -h, --help     Print help
  -V, --version  Print version
```

## hc agents

```text
The agent host: chats with agents, for windows that show them

Usage: hc agents [OPTIONS] <COMMAND>

Commands:
  connect    Speak HTTP/2 with the agent host over stdin/stdout, starting it if needed
  last       The last answer of a helper, whole
  claim      Follow an agent that runs already: its stops come to you as messages
  release    Stop following a helper. It works on, for nobody
  close      Close your helper and all helpers under it for good. Their chats go away from Circus, also after `hc kill`. Their history stays
  give-back  Give a helper back to its owner after a person talked with it
  rename     Give your own chat a title. Only an agent in a chat of Circus can run this
  help       Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help

`hc agents start` gives an agent a task, and `hc agents profiles` lists the kinds of helpers for it: see `hc agents start --help`.
```

## hc agents claim

```text
Follow an agent that runs already: its stops come to you as messages

Usage: hc agents claim [OPTIONS] <TERMINAL>

Arguments:
  <TERMINAL>  

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc agents close

```text
Close your helper and all helpers under it for good. Their chats go away from Circus, also after `hc kill`. Their history stays

Usage: hc agents close [OPTIONS] <TERMINAL>

Arguments:
  <TERMINAL>  

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc agents connect

```text
Speak HTTP/2 with the agent host over stdin/stdout, starting it if needed

Usage: hc agents connect [OPTIONS]

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  On another machine (see `hc machine ls`)
  -h, --help          Print help
```

## hc agents done

```text
Tell your user that the task is finished: your chat lights up when you stop. Leave it out when you stop only to wait

Usage: hc agents done [OPTIONS]

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc agents give-back

```text
Give a helper back to its owner after a person talked with it

Usage: hc agents give-back [OPTIONS] <TERMINAL>

Arguments:
  <TERMINAL>  

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc agents last

```text
The last answer of a helper, whole

Usage: hc agents last [OPTIONS] <TERMINAL>

Arguments:
  <TERMINAL>  

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc agents profiles

```text
The kinds of helpers that your user described, for `hc agents start --profile`

Usage: hc agents profiles [OPTIONS]

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc agents release

```text
Stop following a helper. It works on, for nobody

Usage: hc agents release [OPTIONS] <TERMINAL>

Arguments:
  <TERMINAL>  

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc agents rename

```text
Give your own chat a title. Only an agent in a chat of Circus can run this

Usage: hc agents rename [OPTIONS] <TITLE>

Arguments:
  <TITLE>  

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc agents start

```text
Start an agent in a chat of its own and give it a task. When an agent runs this, the new one is its helper: each stop comes back as a message.

Usage: hc agents start [OPTIONS] <message>

Options:
  --title <TITLE>       A few words that name its chat for your user. Without it, the chat shows the start of the task
  --profile <NAME>      One of `hc agents profiles`: it sets the agent, the model and the effort. Your own options win
  --agent <AGENT>       claude, codex, opencode or pi (default: the same as yours)
  --fork                Let the helper start with your whole conversation
  --cwd <CWD>           Its folder (default: this one)
  --model <MODEL>       The model, or a part of its name that only one model has
  --effort <EFFORT>     How much it thinks, such as low or high
  --set <OPTION=VALUE>  Another option of the agent
  --json                JSON output even in a terminal
  --help                Print help
```

## hc attach

```text
Put this terminal on a core terminal (detach: ctrl+\)

Usage: hc attach [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json               JSON output even in a terminal
      --observe            Observe without controlling size or display; input requires observer_input
      --history <HISTORY>  Scrollback lines to show first (main screen only) [default: 0]
  -h, --help               Print help
```

## hc browser

```text
Use web pages in a browser of your own

Usage: hc browser [ARGS]...

The program reads its arguments itself.
```

## hc clowns icon

```text
Give yourself an icon, if you are a clown: a square SVG or picture that is clear at 16 pixels. An icon that your user chose stays

Usage: hc clowns icon [OPTIONS] <file>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc clowns new

```text
Make a clown in your project: a permanent agent with a chat, a name and a home of its own. It works in the folder of the project and begins with its task at once. Make one only if your user asks for it

Usage: hc clowns new [OPTIONS] <name> <task>

Options:
  --project <NAME>  Another project than yours
  --agent <AGENT>   Which agent plays it, such as claude (default: yours)
  --model <MODEL>   Another model than the usual one
  --level <LEVEL>   Another reasoning level than the usual one
  --json            JSON output even in a terminal
  --help            Print help
```

## hc codemode

```text
Run JavaScript that reads and changes files, runs commands and asks language servers

Usage: hc codemode [ARGS]...

The program reads its arguments itself.
```

## hc connect

```text
Speak the protocol over stdin/stdout (`ssh box hc connect`)

Usage: hc connect [OPTIONS]

Options:
      --json               JSON output even in a terminal
      --session <SESSION>  The hc session to reach, like HC_SESSION (one command that reads the same in sh, cmd and PowerShell)
  -h, --help               Print help
```

## hc desktop

```text
Use the windows of the programs on the Windows desktop of the user

Usage: hc desktop [ARGS]...

The program reads its arguments itself.
```

## hc events

```text
Follow fact changes as they happen (one JSON line each when piped)

Usage: hc events [OPTIONS]

Options:
      --json                       JSON output even in a terminal
      --terminal <TERMINAL>        Only this terminal
      --children-of <CHILDREN_OF>  Only children of this terminal
      --label <K=V>                Only terminals carrying all of these labels (repeatable)
      --doc <NAME>                 Documents by name (repeatable); a name ending in `*` is a prefix. Naming narrows, so documents alone hear only them — name a terminal for both
  -h, --help                       Print help
```

## hc exec

```text
Run one program without a terminal, here or on a machine: exactly what it wrote, and its exit code

Usage: hc exec [OPTIONS] <ARGV>...

Arguments:
  <ARGV>...  Program and arguments, run as given (no shell)

Options:
      --json               JSON output even in a terminal
      --on <MACHINE>       Run it on another machine (see `hc machine ls`)
      --cwd <CWD>          Working directory (default: where hc runs; through the API, the core's; with --on, that machine's home)
      --env <K=V>          Set on top of the core's environment, key=value (repeatable)
      --timeout <TIMEOUT>  Seconds before it and everything it started are ended (default 60, at most 600)
  -i, --stdin              Feed what is piped into hc to its stdin
  -h, --help               Print help
```

## hc file

```text
Read, write or edit a file here or on a machine: an agent's hands there

Usage: hc file [OPTIONS] <COMMAND>

Commands:
  read   Print a text file, or lines of it (--offset, --limit)
  write  Write what is piped in as the file, making missing folders
  edit   Replace exact text found once (--old X --new Y, repeatable); all or none
  help   Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc file edit

```text
Replace exact text found once (--old X --new Y, repeatable); all or none

Usage: hc file edit [OPTIONS] --old <OLD> --new <NEW> <PATH>

Arguments:
  <PATH>  The file: absolute, or from `cwd`

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  On another machine (see `hc machine ls`)
      --cwd <CWD>     Where a relative path starts (default: where hc runs; through the API, the core's; with --on, that machine's home)
      --old <OLD>     Exact text found once in the file (repeatable, paired with --new in order)
      --new <NEW>     What replaces it
  -h, --help          Print help
```

## hc file read

```text
Print a text file, or lines of it (--offset, --limit)

Usage: hc file read [OPTIONS] <PATH>

Arguments:
  <PATH>  The file: absolute, or from `cwd`

Options:
      --json             JSON output even in a terminal
      --on <MACHINE>     On another machine (see `hc machine ls`)
      --cwd <CWD>        Where a relative path starts (default: where hc runs; through the API, the core's; with --on, that machine's home)
      --offset <OFFSET>  The first line to give, from 1
      --limit <LIMIT>    At most this many lines (default: all, up to 8 MB)
  -h, --help             Print help
```

## hc file write

```text
Write what is piped in as the file, making missing folders

Usage: hc file write [OPTIONS] <PATH>

Arguments:
  <PATH>  The file: absolute, or from `cwd`

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  On another machine (see `hc machine ls`)
      --cwd <CWD>     Where a relative path starts (default: where hc runs; through the API, the core's; with --on, that machine's home)
  -h, --help          Print help
```

## hc forward

```text
Forward a local loopback port to a Herdr Network machine

Usage: hc forward [OPTIONS] <MACHINE> <PORT|LOCAL:REMOTE>

Arguments:
  <MACHINE>            Herdr Network machine serving the remote port
  <PORT|LOCAL:REMOTE>  One port for both ends, or separate local and remote ports

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc get

```text
Show one terminal

Usage: hc get [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc github

```text
Work with GitHub under the account that the user selected

Usage: hc github [ARGS]...

The program reads its arguments itself.
```

## hc history prompt

```text
Show which system prompt, tools, instruction files and skills a chat had, and when they changed. Without AGENT/CHAT it shows your own chat

Usage: hc history prompt [OPTIONS] [chat]

Options:
  --at <WHEN>    At this time, at the ID of a step, or at the start (default: now)
  --diff <WHEN>  Only what changed from then until --at, as a diff
  --part <NAME>  The text of one part. Without it, only the names and sizes are shown
  --page <N>     The next page of a long part
  --json         JSON output even in a terminal
  --help         Print help
```

## hc history search

```text
Find what happened in the chats of your user: in messages, commands and their results. It also finds what your own chat lost when its context was compacted

Usage: hc history search [OPTIONS] <words...>

Options:
  --own             Only your own chat
  --project <NAME>  Only a project with this in its name
  --chat <CHAT>     Only chats with this in their name, or one chat as AGENT/CHAT
  --agent <AGENT>   Only chats of claude, codex, opencode or pi
  --since <TIME>    From this time: 30m, 12h, 3d, 2w, 2026-12-24 or 2026-12-24T18:30
  --until <TIME>    Before this time, in the same forms
  --messages        Only messages, without commands and other steps
  --failed          Only steps that failed
  --limit <N>       How many results to print (default: 10, at most 100)
  --json            JSON output even in a terminal
  --help            Print help
```

## hc history show

```text
Show a step or a message that `hc history search` found, with the steps around it

Usage: hc history show [OPTIONS] <id>

Options:
  --around <N>  How many steps to show before and after it (default: 3, at most 30)
  --part <N>    The next part of a long step
  --json        JSON output even in a terminal
  --help        Print help
```

## hc interrupt

```text
Press the stop key and report what happened

Usage: hc interrupt [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json               JSON output even in a terminal
      --timeout <TIMEOUT>  Seconds to watch for an effect (default 10)
  -h, --help               Print help
```

## hc keep

```text
Keep a live terminal after loss (--off disables)

Usage: hc keep [OPTIONS] <TERMINAL> [-- <RECOVER>...]

Arguments:
  <TERMINAL>    The terminal: `t7`, a name, or `machine/t7`
  [RECOVER]...  After `--`: the recovery command: after every loss the core runs it in place of a shell, retrying with backoff while it fails; it is never consumed. The core never reads or derives it. Folder and environment stay. Absent leaves it as it is; empty or `--off` forgets it. Over the API it may also be the whole record `{command, folder?, env?}`, which replaces command, folder and environment

Options:
      --json        JSON output even in a terminal
      --off         Keep this live terminal after loss. Existing streams end with the loss reason; reattach after `restarted`
      --no-recover  Forget the recovery command, keep the terminal kept
  -h, --help        Print help
```

## hc keys

```text
Press named keys (enter, esc, up, ctrl+c, alt+x, f5, a...)

Usage: hc keys [OPTIONS] <TERMINAL> <KEYS>...

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <KEYS>...   Key names: enter, esc, tab, up, ctrl+c, alt+x, f5, a, ...

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc kill

```text
End a terminal's program (hangup, then escalate)

Usage: hc kill [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc label

```text
Set labels (key=value; key= removes)

Usage: hc label [OPTIONS] <TERMINAL> <K=V>...

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <K=V>...    Labels to set, key=value; `key=` removes one

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc linear

```text
Work with the tasks and documents of Linear

Usage: hc linear [ARGS]...

The program reads its arguments itself.
```

## hc ls

```text
List live terminals

Usage: hc ls [OPTIONS]

Options:
      --all           Include finished terminals
      --json          JSON output even in a terminal
      --on <MACHINE>  List terminals on another machine (see `hc machine ls`)
      --label <K=V>   Only terminals carrying all of these labels (repeatable)
      --table         Print a table even when output is piped
  -h, --help          Print help
```

## hc machine

```text
Other machines

Usage: hc machine [OPTIONS] <COMMAND>

Commands:
  add     Add a machine you reach with ssh: hc machine add vps
  ls      List machines
  login   Log in again (a password or code) after the machine says it needs one. On Windows: reconnect once its SSH keys work
  update  Copy this hc there and restart hc there (its terminals keep running)
  rename  Give a machine a new name here
  rm      Forget a machine
  help    Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc machine add

```text
Add a machine you reach with ssh: hc machine add vps

Usage: hc machine add [OPTIONS] [TARGET]

Arguments:
  [TARGET]  How ssh reaches it: `vps`, `can@10.0.0.7`, `can@10.0.0.7:2222`, a Host from ~/.ssh/config

Options:
      --json               JSON output even in a terminal
      --via <COMMAND>      Reach it with this command instead of ssh: it is given a shell line to run there as its last argument, like ssh (`ssh -p 2222 -i key user@ip`, `fly ssh console -a app --pty=false -C`). It must pass bytes both ways untouched and ask nothing. Needs --name. On Windows, a program and its arguments (CommandLineToArgvW split, no shell), with the remote line appended as one argument, no console window; Unix stays an sh line. WSL: --via 'wsl.exe -d Ubuntu -e sh -c' --name wsl
      --hidden             Hide from interactive pickers and client sidebars (e.g. short-lived sandboxes). hc treats it like any other machine; remove it with `hc machine rm`
      --install            Copy this hc there when it has none or one too old, without asking (for scripts; in a terminal you are asked)
      --name <NAME>        What to call it here (default: the target's host)
      --session <SESSION>  The hc session on that machine (default: its default)
  -h, --help               Print help
```

## hc machine login

```text
Log in again (a password or code) after the machine says it needs one. On Windows: reconnect once its SSH keys work

Usage: hc machine login [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc machine ls

```text
List machines

Usage: hc machine ls [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc machine rename

```text
Give a machine a new name here

Usage: hc machine rename [OPTIONS] <MACHINE> <NEW_NAME>

Arguments:
  <MACHINE>   The machine's name now
  <NEW_NAME>  Its new name. Addresses with the old one stop working

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc machine rm

```text
Forget a machine

Usage: hc machine rm [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --json  JSON output even in a terminal
      --ssh   Remove only the SSH entry, even when a network device has the same name
  -h, --help  Print help
```

## hc machine update

```text
Copy this hc there and restart hc there (its terminals keep running)

Usage: hc machine update [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc memory add

```text
Store what other chats of your project need later, such as a decision or a lesson. Search first: a record that exists needs a correction. Your user sees it in the chat and can undo it

Usage: hc memory add [OPTIONS] <name>

Options:
  --catalog <NAME>  The catalog. `hc memory ls` shows them, and a new name makes a new one
  --about <TEXT>    What belongs into the catalog, in one line. A new catalog needs it
  --summary <TEXT>  What the record says, in one line. Other agents decide by it if they read the record
  --kind <KIND>     fact, reading, interpretation, episode, decision, lesson (default for a new record: fact). A reading is what a source says, and an interpretation is how somebody understands the facts
  --date <DAY>      The day that the record is about, as 2026-12-24 (default for a new record: today)
  --text <TEXT>     The details in Markdown, with the reason and the source. [[m12]] or [[catalog/name]] is a link to a record
  --file <FILE>     Take the text from this file
  --global          Store it in the global memory, which the agents of all projects read. Only for what is useful in every project. From a private project, only when your user asks for it
  --json            JSON output even in a terminal
  --help            Print help
```

## hc memory catalog

```text
Give a catalog of your project another name or description

Usage: hc memory catalog [OPTIONS] <catalog>

Options:
  --name <TEXT>   Another name
  --about <TEXT>  What belongs into it, in one line
  --global        A catalog of the global memory
  --json          JSON output even in a terminal
  --help          Print help
```

## hc memory delete

```text
Delete a record that is wrong or has no use any more. It can be undone

Usage: hc memory delete [OPTIONS] <id>

Options:
  --version <N>  Required: the version that you read
  --json         JSON output even in a terminal
  --help         Print help
```

## hc memory edit

```text
Correct a record or move it to another catalog. What you leave out stays as it is

Usage: hc memory edit [OPTIONS] <id>

Options:
  --version <N>     Required: the version that you read
  --name <TEXT>     Another name
  --catalog <NAME>  The catalog. `hc memory ls` shows them, and a new name makes a new one
  --about <TEXT>    What belongs into the catalog, in one line. A new catalog needs it
  --summary <TEXT>  What the record says, in one line. Other agents decide by it if they read the record
  --kind <KIND>     fact, reading, interpretation, episode, decision, lesson (default for a new record: fact). A reading is what a source says, and an interpretation is how somebody understands the facts
  --date <DAY>      The day that the record is about, as 2026-12-24 (default for a new record: today)
  --text <TEXT>     The details in Markdown, with the reason and the source. [[m12]] or [[catalog/name]] is a link to a record
  --file <FILE>     Take the text from this file
  --to <PLACE>      Move it to your own project or to the global memory: project or global. For global, the same holds as for `hc memory add --global`
  --json            JSON output even in a terminal
  --help            Print help
```

## hc memory export

```text
Print all records of your project with their texts as JSON, for a program. To read, use `hc memory search`: it needs much less of your context

Usage: hc memory export [OPTIONS]

Options:
  --global  The global memory
  --json    JSON output even in a terminal
  --help    Print help
```

## hc memory import

```text
Store many records of another program at once, all or none. The file has the JSON of `hc memory export`; `id` and `version` are not needed. A record with the catalog and the name of an old one corrects it, so you can run it again

Usage: hc memory import [OPTIONS] <file>

Options:
  --global  Store them in the global memory. The same holds as for `hc memory add --global`
  --json    JSON output even in a terminal
  --help    Print help
```

## hc memory ls

```text
List the catalogs of the memory with what belongs into them, or the records of one catalog

Usage: hc memory ls [OPTIONS] [catalog]

Options:
  --project <NAME>  Only this project
  --global          Only the global memory
  --json            JSON output even in a terminal
  --help            Print help
```

## hc memory model

```text
Show the decision models that can pick the records for each message of your user, or choose one: with it, an agent gets the records that match such a message without a search. The message, the answer before it and up to 100 summaries go to the service of this model, so choose one only when your user asks for it. `none` turns it off

Usage: hc memory model [OPTIONS] [id]

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc memory search

```text
Find what agents and your user stored about a subject, in the global memory and in the outermost project around your chat with all projects in it. A record needs only one of the words, and the best ones come first

Usage: hc memory search [OPTIONS] <words...>

Options:
  --project <NAME>  Only this project of `hc memory ls`
  --global          Only the global memory
  --limit <N>       How many records to print (default: 10, at most 100)
  --json            JSON output even in a terminal
  --help            Print help
```

## hc memory show

```text
Read a record with its links, its source and the version that a change of it needs

Usage: hc memory show [OPTIONS] <id>

Options:
  --page <N>     The next page of a long text
  --history      Also who changed it, and when
  --version <N>  An older version of it, as --history shows it
  --json         JSON output even in a terminal
  --help         Print help
```

## hc memory undo

```text
Take back the last change of a record, also a deletion

Usage: hc memory undo [OPTIONS] <id>

Options:
  --version <N>  Required: the version that this change made
  --json         JSON output even in a terminal
  --help         Print help
```

## hc process

```text
Register or observe a terminal process instance

Usage: hc process [OPTIONS] --pid <PID> <TERMINAL>

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json           JSON output even in a terminal
      --pid <PID>      The process ID as observed on the terminal's machine
      --token <TOKEN>  A token previously returned for this process instance
  -h, --help           Print help
```

## hc put

```text
Send a local file beside a terminal (on its machine); prints where it landed

Usage: hc put [OPTIONS] <TERMINAL> <FILE>

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <FILE>      The file's name, kept so `.png` stays `.png` (CLI: the local file to send)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc read

```text
Print a terminal's screen and history

Usage: hc read [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json           JSON output even in a terminal
      --lines <LINES>  Lines of history above the screen [default: 0]
  -h, --help           Print help
```

## hc restart

```text
Restart a kept terminal in place with its recovery command

Usage: hc restart [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc rm

```text
Remove a finished terminal

Usage: hc rm [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc routines edit

```text
Change a routine

Usage: hc routines edit [OPTIONS] <name>

Options:
  --rename <NAME>  A new name
  --task <TEXT>    What to do. It replaces the old text
  --at <TIME>      The time of day, such as 08:30, together with --days or --date
  --days <DAYS>    daily, weekdays, weekend or days such as mon,thu
  --date <DATE>    Only once, on this day, such as 2027-01-31
  --every <TIME>   An interval, such as 30m or 2h, instead of --at
  --tell <WHAT>    all, important or failures: which results your user gets in the chat (default: all). Change it only if your user asks
  --start <HOW>    fork or clean: whether a run knows your chat (default: fork)
  --model <MODEL>  Another model than yours, or default
  --level <LEVEL>  Another reasoning level than yours, or default
  --reason <TEXT>  Why you do it by yourself. Your user sees it. Leave it out if your user asked
  --json           JSON output even in a terminal
  --help           Print help
```

## hc routines failed

```text
In a run of a routine: you cannot do the task. Your user sees the reason. Three failures in a row turn the routine off

Usage: hc routines failed [OPTIONS] <reason>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc routines important

```text
In a run of a routine: your user must see its result soon

Usage: hc routines important [OPTIONS]

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc routines ls

```text
List your routines, if you are a clown, with their next start and their last run

Usage: hc routines ls [OPTIONS]

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc routines new

```text
Make a routine: work that you do at set times, also while your user is away. Each run is a chat of its own, and its last message comes into this chat. It is on at once

Usage: hc routines new [OPTIONS] <name> <task>

Options:
  --at <TIME>      The time of day, such as 08:30, together with --days or --date
  --days <DAYS>    daily, weekdays, weekend or days such as mon,thu
  --date <DATE>    Only once, on this day, such as 2027-01-31
  --every <TIME>   An interval, such as 30m or 2h, instead of --at
  --tell <WHAT>    all, important or failures: which results your user gets in the chat (default: all). Change it only if your user asks
  --start <HOW>    fork or clean: whether a run knows your chat (default: fork)
  --model <MODEL>  Another model than yours, or default
  --level <LEVEL>  Another reasoning level than yours, or default
  --reason <TEXT>  Why you do it by yourself. Your user sees it. Leave it out if your user asked
  --json           JSON output even in a terminal
  --help           Print help
```

## hc routines off

```text
Stop the starts of a routine. It stays in the list, and a run that works goes on

Usage: hc routines off [OPTIONS] <name>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc routines on

```text
Let a routine start by itself again

Usage: hc routines on [OPTIONS] <name>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc routines rm

```text
Delete a routine and its runs

Usage: hc routines rm [OPTIONS] <name>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc routines run

```text
Start a routine now, also one that is off

Usage: hc routines run [OPTIONS] <name>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc run

```text
Start a program, or a template by name with its task: hc run reviewer "review src/x.rs"

Usage: hc run [OPTIONS] [ARGV]...

Arguments:
  [ARGV]...  Program and arguments, or a template name and its task. With neither argv nor line: that machine's own shell

Options:
      --json               JSON output even in a terminal
      --name <NAME>        Name, unique among live terminals: 1-32 of a-z 0-9 - _ 
      --cwd <CWD>          Working directory (default: where hc runs; through the API, the core's; with --on, that machine's home)
      --on <MACHINE>       Run it on another machine (see `hc machine ls`); its address is `machine/t7`
      --label <K=V>        Labels, key=value (repeatable)
      --parent <PARENT>    Parent terminal (default: the terminal it is started from)
      --no-parent          No parent, even when started from a terminal
      --no-notify          Don't type notes about it into its parent
      --outlive-parent     Keep it running when its parent's program ends (by default it ends too)
      --rm                 Remove it right after it exits (once a waiting parent has the exit code)
      --keep               Recover a lost terminal in place using its OSC 7577 resume command, if available, or a shell
      --bg                 Start it and come back at once (a server, several workers)
      --timeout <TIMEOUT>  Seconds before a wait checks in, leaving it running (default: config `wait_timeout`, else 180)
  -h, --help               Print help
```

## hc schema

```text
Every API method with its JSON Schema, for app builders

Usage: hc schema [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc search-services connect

```text
Try the key of a service and save it

Usage: hc search-services connect [OPTIONS] <service>

Options:
  --key <KEY>  The key. The user gets it on the page of the service
  --json       JSON output even in a terminal
  --help       Print help
```

## hc search-services credit

```text
Show what is left at the services with a key

Usage: hc search-services credit [OPTIONS]

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc search-services forget

```text
Delete the key of a service

Usage: hc search-services forget [OPTIONS] <service>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc search-services show

```text
Show which services can search the web, and which one does it

Usage: hc search-services show [OPTIONS]

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc search-services use

```text
Search the web with this service

Usage: hc search-services use [OPTIONS] <service>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc send

```text
Paste text into a terminal and press Enter (waits for a person's unfinished draft)

Usage: hc send [OPTIONS] <TERMINAL> <TEXT>

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <TEXT>      Pasted, then submitted with Enter

Options:
      --force              Type even if the program is blocked (it may answer its dialog)
      --json               JSON output even in a terminal
      --if <STATUS>        Only type if the status is exactly this [possible values: idle, working]
      --wait               Then wait for the turn this send started
      --timeout <TIMEOUT>  With wait: seconds before it checks in (default: config, else 180)
      --from <NAME>        The name of the script that sends, for the agent that reads it. A message from an agent has its address anyway
  -h, --help               Print help
```

## hc server

```text
Start, stop or inspect the core

Usage: hc server [OPTIONS] <COMMAND>

Commands:
  start    Start a stopped core using this shell's environment
  stop     
  status   
  restart  Restart the core with its existing environment. Running programs stay alive
  help     Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc server restart

```text
Restart the core with its existing environment. Running programs stay alive.

If the core is stopped, it starts with the platform's default environment. Use --fresh to take this shell's environment.

Usage: hc server restart [OPTIONS]

Options:
      --fresh
          Take this shell's environment for new terminals; run from a terminal outside Herdr

      --json
          JSON output even in a terminal

  -h, --help
          Print help (see a summary with '-h')
```

## hc server start

```text
Start a stopped core using this shell's environment

Usage: hc server start [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc server status

```text
Usage: hc server status [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc server stop

```text
Usage: hc server stop [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc sleep

```text
Put an eligible terminal to sleep, keeping its screen and record

Usage: hc sleep [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc stream

```text
Stream binary stdin, stdout and stderr through Herdr Network

Usage: hc stream [OPTIONS] --on <MACHINE> <ARGV>...

Arguments:
  <ARGV>...  Program and arguments, or one quoted shell line

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  Herdr Network machine to run on
      --cwd <CWD>     Directory on that machine (defaults to its home)
  -h, --help          Print help
```

## hc tasks cancel

```text
End your task without a result

Usage: hc tasks cancel [OPTIONS] <reason>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc tasks copy

```text
Show the copy of the tasks that Linear gets and its last round, or turn it on or off. Do it only when the user asks for it. `on` first shows what would go to Linear, and `now` does not wait for the next round

Usage: hc tasks copy [OPTIONS] [state]

Options:
  --project <NAME>   The project of Circus (default: the project of your chat)
  --to <PROJECT>     The Linear project, for a project without an import
  --confirm <COUNT>  Start the copy, after the user saw what it sends and agreed
  --every <MINUTES>  The pause between two rounds, for all projects (default: 30)
  --json             JSON output even in a terminal
  --help             Print help
```

## hc tasks done

```text
Finish your task. It needs a Verification

Usage: hc tasks done [OPTIONS] [number]

Options:
  --verification <TEXT>  How you checked the result. It replaces the old one
  --json                 JSON output even in a terminal
  --help                 Print help
```

## hc tasks edit

```text
Change a task, or give several tasks at once the same milestone, parent, priority, labels, links, status or project. A text replaces the old one, and this needs the version from `hc tasks show`

Usage: hc tasks edit [OPTIONS] <numbers...>

Options:
  --title <TEXT>         A new title
  --status <STATUS>      next or backlog. This also opens a finished task again
  --priority <PRIORITY>  urgent, high, medium or low
  --reason <TEXT>        Why it has this priority
  --milestone <NAME>     The larger goal that it belongs to, by its name in `hc tasks milestone ls`, or none. Without one, the milestone of its parent counts
  --parent <NUMBER>      The larger task that it is a part of, or none
  --label <LABEL>        Its kind or area
  --project <NAME>       Its project, or none (default: the project of your chat)
  --blocks <NUMBER>      A task that waits for this one
  --blocked-by <NUMBER>  A task that must end first
  --related <NUMBER>     Another task that belongs to it
  --description <TEXT>   The problem, the wanted result and the decisions
  --unlabel <LABEL>      Take a label away
  --unlink <NUMBER>      Take all links to this task away
  --state <TEXT>         Where the work is now, for you after a compaction or for the next agent. Facts only: the steps are in `hc todo`
  --findings <TEXT>      What you learned that others need
  --deviations <TEXT>    Where the work differs from the description, and why
  --verification <TEXT>  How you checked the result
  --append               Add the texts to the end of the old ones. This needs no version
  --version <VERSION>    The version of the texts that you read
  --json                 JSON output even in a terminal
  --help                 Print help
```

## hc tasks import

```text
Bring all tasks and milestones of a Linear project into a project of Circus. Those that are here already stay as they are, and get their parent if they have none

Usage: hc tasks import [OPTIONS] <project>

Options:
  --into <NAME>  The project of Circus (default: the project of your chat)
  --json         JSON output even in a terminal
  --help         Print help
```

## hc tasks leave

```text
Let your task go, unfinished. Its State and steps stay for the next agent

Usage: hc tasks leave [OPTIONS]

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc tasks ls

```text
List the open tasks of your project, those in work and the most important ones first

Usage: hc tasks ls [OPTIONS]

Options:
  --status <STATUS>   One of: backlog, next, working, done, canceled
  --label <LABEL>     Only tasks with this label
  --milestone <NAME>  Only tasks of this milestone, or none for those without one
  --parent <NUMBER>   Only the parts of this task, or none for those that are no part
  --project <NAME>    Another project, or none (default: the outermost project around your chat, with all projects in it)
  --all               The tasks of all projects
  --limit <N>         How many to print (default: 50)
  --json              JSON output even in a terminal
  --help              Print help
```

## hc tasks milestone edit

```text
Change a milestone. A new description replaces the old one, and this needs the version from `hc tasks milestone show`

Usage: hc tasks milestone edit [OPTIONS] <name>

Options:
  --rename <NAME>       A new name. Its tasks stay in it
  --status <STATUS>     finished or open
  --description <TEXT>  What is there when it is finished, and why
  --date <DATE>         The day when it must be finished, such as 2027-02-28, or none
  --after <NAME>        Put it behind this milestone
  --first               Put it before all others
  --project <NAME>      Its project (default: the outermost project around your chat)
  --version <VERSION>   The version that you read
  --json                JSON output even in a terminal
  --help                Print help
```

## hc tasks milestone ls

```text
List the open milestones of your project in their order, each with its number of finished tasks

Usage: hc tasks milestone ls [OPTIONS]

Options:
  --project <NAME>  Its project (default: the outermost project around your chat)
  --all             Also the finished ones
  --json            JSON output even in a terminal
  --help            Print help
```

## hc tasks milestone new

```text
Make a milestone, at the end of the others

Usage: hc tasks milestone new [OPTIONS] <name>

Options:
  --description <TEXT>  What is there when it is finished, and why
  --date <DATE>         The day when it must be finished, such as 2027-02-28, or none
  --after <NAME>        Put it behind this milestone
  --first               Put it before all others
  --project <NAME>      Its project (default: the outermost project around your chat)
  --json                JSON output even in a terminal
  --help                Print help
```

## hc tasks milestone rm

```text
Remove a milestone that has no tasks

Usage: hc tasks milestone rm [OPTIONS] <name>

Options:
  --project <NAME>  Its project (default: the outermost project around your chat)
  --json            JSON output even in a terminal
  --help            Print help
```

## hc tasks milestone show

```text
Show a milestone with its description and all its tasks

Usage: hc tasks milestone show [OPTIONS] <name>

Options:
  --project <NAME>  Its project (default: the outermost project around your chat)
  --json            JSON output even in a terminal
  --help            Print help
```

## hc tasks new

```text
Make a task

Usage: hc tasks new [OPTIONS] <title>

Options:
  --priority <PRIORITY>  urgent, high, medium or low
  --reason <TEXT>        Why it has this priority
  --milestone <NAME>     The larger goal that it belongs to, by its name in `hc tasks milestone ls`, or none. Without one, the milestone of its parent counts
  --parent <NUMBER>      The larger task that it is a part of, or none
  --label <LABEL>        Its kind or area
  --project <NAME>       Its project, or none (default: the project of your chat)
  --blocks <NUMBER>      A task that waits for this one
  --blocked-by <NUMBER>  A task that must end first
  --related <NUMBER>     Another task that belongs to it
  --description <TEXT>   The problem, the wanted result and the decisions
  --status <STATUS>      next or backlog (default: next)
  --take                 Begin to work on it at once
  --json                 JSON output even in a terminal
  --help                 Print help
```

## hc tasks note

```text
Write a line into the log of a task, such as a milestone or a decision

Usage: hc tasks note [OPTIONS] <number> <text>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc tasks restore

```text
Give tasks the texts and the log that they had in an earlier tool, from a JSON file. A text that a task has here already stays. Do it only when the user asks for it

Usage: hc tasks restore [OPTIONS] <file>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc tasks search

```text
Find tasks by the words in all their texts, also finished ones

Usage: hc tasks search [OPTIONS] <words...>

Options:
  --status <STATUS>   One of: backlog, next, working, done, canceled
  --label <LABEL>     Only tasks with this label
  --milestone <NAME>  Only tasks of this milestone, or none for those without one
  --parent <NUMBER>   Only the parts of this task, or none for those that are no part
  --project <NAME>    Another project, or none (default: the outermost project around your chat, with all projects in it)
  --all               The tasks of all projects
  --limit <N>         How many to print (default: 50)
  --json              JSON output even in a terminal
  --help              Print help
```

## hc tasks show

```text
Show a task with its State, steps and all other texts. Without a number: the task that you work on. Run it after your context was compacted or your chat started again

Usage: hc tasks show [OPTIONS] [number]

Options:
  --log   The whole log, not only its end
  --json  JSON output even in a terminal
  --help  Print help
```

## hc tasks take

```text
Begin to work on a task. Your chat has one task at most, and a task has one chat at most

Usage: hc tasks take [OPTIONS] <number>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc templates

```text
Templates you can run by name (~/.config/herdr-core/templates)

Usage: hc templates [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc todo

```text
Show the steps of your work. They belong to your task, or to your chat while it has none

Usage: hc todo [OPTIONS]

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc todo add

```text
Add steps, one for each text. If all steps are done, the new ones replace them

Usage: hc todo add [OPTIONS] <texts...>

Options:
  --after <STEP>  Put them behind this step, or behind 0 (default: at the end)
  --json          JSON output even in a terminal
  --help          Print help
```

## hc todo clear

```text
Remove all finished steps. The log of your task keeps their texts

Usage: hc todo clear [OPTIONS]

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc todo done

```text
Mark steps as done

Usage: hc todo done [OPTIONS] [steps...]

Options:
  --all   All steps
  --undo  Take the mark away
  --json  JSON output even in a terminal
  --help  Print help
```

## hc todo edit

```text
Change the text of a step

Usage: hc todo edit [OPTIONS] <step> <text>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc todo rm

```text
Remove steps. The numbers of the later ones change

Usage: hc todo rm [OPTIONS] <steps...>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc todo start

```text
Mark the step that you work on now

Usage: hc todo start [OPTIONS] <step>

Options:
  --json  JSON output even in a terminal
  --help  Print help
```

## hc update

```text
Swap this hc for another build and restart (terminals keep running)

Usage: hc update [OPTIONS]

Options:
      --from <FILE>      A herdr-core binary to use (default: download the latest release)
      --json             JSON output even in a terminal
      --version <X.Y.Z>  At least this release (`0.1.4`): nothing changes when this hc is already that or newer
      --force            Allow an older version (saved state only moves forward), or a release of another protocol generation
  -h, --help             Print help
```

## hc wait

```text
Wait for your children (--children any) or one terminal; a message to you also ends it

Usage: hc wait [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]
          The terminal; with `children`, whose children (default: the caller)

Options:
      --children <CHILDREN>
          Wait on children. Use all until none is working, or any for news or a message to you.
          
          `all`: until none of the children is working (one that hasn't reported yet counts as working). `any`: the parent's unseen news (a turn ended, it blocked, it hit an error, it exited), else the next child to stop working. For the parent itself, a message typed into it while it worked also ends the wait (reason `message`). With no news, message, or working child, `any` returns immediately. A child with a sent launch task counts as working until its turn advances past delivery, or it reports done, blocked, error, or exits. Startup idle does not complete that task in either mode. Without a launch task, idle still counts as stopped.
          
          [possible values: any, all]

      --json
          JSON output even in a terminal

      --output <OUTPUT>
          For programs, not agents: end when output printed after the wait started contains this text (plain text, escape sequences stripped). Blocked, error or exit end it too

      --timeout <TIMEOUT>
          Seconds before it checks in (default: config `wait_timeout`, else 180)

  -h, --help
          Print help (see a summary with '-h')
```

## hc wake

```text
Wake a sleeping terminal with its recovery command

Usage: hc wake [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## hc websearch

```text
Search the web and pictures

Usage: hc websearch [ARGS]...

The program reads its arguments itself.
```
