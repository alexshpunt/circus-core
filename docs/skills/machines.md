---
name: machines
description: "Work on another computer: run programs, read and edit files, pipe bytes and forward ports there"
---

# Work on another machine

Add the machine once, then use `--on`. Your own file tools reach only this machine.

```sh
circus machine add vps                      # a host of ssh; --via <cmd> for another way to reach it
circus run --on vps --cwd /srv/app cargo test
circus ls --on vps                          # addresses like vps/t7
circus exec --on vps git status
circus file read --on vps /srv/app/x.rs
circus file edit --on vps /srv/app/x.rs --old 'a' --new 'b'
printf 'text' | circus file write --on vps /srv/app/note.txt
```

- `circus machine ls` lists the machines. `circus machine rename <name> <new>` and `circus machine rm <name>` change the list.
- `circus machine login <name>` signs in again if the machine asks for it. `circus machine update <name>` copies this circus there.
- On a Herdr Network machine, `circus stream --on box -- cat` pipes binary stdin and stdout, with stderr and the exit code
  apart. `circus forward box 8080:80` connects 127.0.0.1:8080 to port 80 there. Both end with ctrl+c.
- To follow a machine across renames, use its `route_id` from `circus machine ls --json` with `--on`, or as the prefix in
  `<route_id>/t7`.
- If a host of ssh and a network device share a name, `circus machine rm --ssh <name>` removes the host of ssh.

`circus agents start --on vps "..."` starts a helper with a chat there, see `circus --skill helpers`.

A chat that your user opened on another machine belongs to the computer whose list has it, and a helper there to the computer of
its owner. There, `circus tasks`, `circus todo`,
`circus memory` and `circus history` work with the data of that computer. They fail as long as it is not connected.

## Files

- `{state}/machines.json`: the machines. Change it only with `circus machine`.
