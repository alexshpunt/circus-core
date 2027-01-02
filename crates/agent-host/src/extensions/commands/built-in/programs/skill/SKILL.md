---
name: programs
description: "GitHub, Linear, web pages in a browser, the windows of a Windows desktop, and JavaScript over files and commands"
---

# Programs for the work outside of files

Each program has its own guide. Read it before the first use.

| Command | What it does | Its guide |
|---|---|---|
| `circus github <args>` | Pull requests, issues, CI and all else of `gh`, with short answers | `circus github --help` |
| `circus linear <args>` | Tasks, projects and documents in Linear | `circus linear --help` |
| `circus browser <args>` | Web pages, also those of a local server | `circus browser skills get core` |
| `circus desktop <args>` | Windows of other programs, screenshots, records of the screen and the sound | `circus desktop --help` |
| `circus codemode [args]` | JavaScript that reads and changes files, runs commands and asks language servers | `circus codemode` |

`circus websearch` searches the web and pictures, see `circus --skill websearch`.

## Browser

- It is the program agent-browser: where its guide says `agent-browser`, write `circus browser`.
- Each chat has a session of its own already, so leave out `--session`, also where the guide wants it. A name from
  `session id` can be the same for two chats.
- `circus browser --auto-connect [edge] <args>` connects to the Chrome or Edge that your user has open, with the logins of your
  user. The browser asks your user to allow it. Open pages with `tab new <url>`: `open` replaces the page of your user. Later
  commands need no option, and `close` only disconnects.
- `circus browser --cdp <port> <args>` connects to the pages inside an Electron program. Start it first with
  `circus desktop open <program> -- --remote-debugging-port=<port>`. It must not run already. A WebView2 program takes the port
  from the variable `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`.

## Desktop

- It works with the Windows desktop of your user. It also has timed keys and mouse (`play`) and a pen with pressure (`pen`).
- For another computer with Windows, add `--machine <host>`: `circus desktop --machine <host> <args>`,
  `circus browser --machine <host> --auto-connect` or `circus browser --machine <host> --cdp <port>`. `<host>` is its name in your
  SSH configuration.

## Files

- `{agents}/programs`: the programs. Circus installs and updates them itself.
