# The fork

Circus Core is a fork of `herdrdev/herdr-core` and follows it. It is the core of Circus. It adds process-instance and foreground membership observations. With them a client can validate a folder report through shell wrappers without accepting a reused PID. They require a new core and holder; recreate terminals opened before the update.

A program that turns on focus reports (DEC mode 1004) gets the current focus at once, also when they are on already, not only at the next change. It counts as focused while any typing viewer is focused: it hears it is unfocused only when the last focused viewer loses focus or leaves. The core takes a new viewer for unfocused, so a viewer whose window has focus must send FOCUS 1 after attaching: `circus attach` does. With a client that does not, a program in a viewer that opened focused is told it is unfocused until the viewer loses and regains focus.

A kept terminal can carry a recovery command: `circus keep <t> -- <argv>`, or `terminal.keep` with `recover: [...]`. The command is a durable recovery record (`recovery` on the terminal: `command`, `folder`, `env`, `revision`, plus the state of the attempts; `terminal.keep` with `recovery` and `expect_revision` for compare-and-set; hello feature `recovery_record`). After the terminal's program is lost to a reboot, a Core crash, a stopped core or a lost holder, the core runs that command again in place of the recovery shell, in the record's folder (else the last folder) with the program's environment plus `recovery.env`. The core stores the argv without reading it and never consumes it: starting it changes nothing, and it never starts a shell by itself while the record is set. A relaunch that fails or dies before it was stable (30 s) is retried at 1.5 s doubling to 60 s with no attempt limit, with the error on the record, in the `recovery.failed` event and on the screen. `circus keep <t> --no-recover` (`recover: []`) forgets it; `--off` forgets it too, and so does a kill or the program's own exit after it ran stable. Ordinary exits and kills stay final and never run it. The agent host sets it for the terminal of a chat, so that the core can wake or restart it. A client can set it for the terminal of an agent, to reopen the session after a reboot. The feature is ported from gab-25's prototype (`gab-25/herdr-core`, branch `feat/recover-command`). An explicit recovery command takes precedence over upstream's OSC 7577 resume report after a loss. Deliberate sleep and wake use the explicit command; an OSC 7577 report alone does not make a terminal eligible for sleep.

A core of the fork from 2026 can refuse input while a program in the terminal is replaced. A newer core never does it, but it passes the frame on from an older core on another machine. The frame has kind 7, which upstream later took for `SIZE_CONTROL`. On a stream that confirmed `size_control`, it sends the refusal as kind 11, on every other stream as kind 7 ([frames](../schema/README.md)). Installed clients of the fork and of upstream both keep working. A client of the fork that starts to ask for `size_control` must read kind 11.

`circus --skill` prints the overview, [manual.md](manual.md), with a line for each skill. `circus --skill <name>` prints one of them: a subject of `circus` from [skills](skills), a built-in extension from the folder `skill` beside its code, or an extension of the app, of Pi or of the user from its own folder `skill`. The fork wrote them, and `circus --help` only leads to them: upstream has a second list of the commands there, and it became old. A new text needs a line in `crates/herdr-core/src/cli/manual.rs`. Tests refuse a command that no skill names, a built-in extension without a skill, a skill that names something that does not exist, and a path that is right only on one machine. [circus-commands.md](circus-commands.md) is generated from the help. The manual and the reference of Herdr Core stay in the repository without a change, but the fork does not use them: `crates/herdr-core/src/SKILL.md`, `crates/herdr-core/src/help.txt` and `docs/commands.md`. <!-- fork-rename: keep --> So a change of them is no conflict. The PR of a synchronization shows it: take what is new for the fork into the manual. More details are in [the circus reference](circus-reference.md).

A change of these texts needs no new build. A file in `~/.local/share/circus-core/manual/<version of circus>/` with its path in the repository, such as `docs/manual.md`, replaces the built-in text. The folder belongs to one version, so a new program uses its own text again.

An agent uses the manual when its instructions, such as `AGENTS.md` or `CLAUDE.md`, have this line:

> Start and message other agents, such as Pi, Codex, Claude Code and OpenCode, with `circus`, not with your own subagent tool, which cannot reach them. Run `circus --skill` first.

The second half of the first sentence is needed: without it, an agent with a subagent tool of its own can take that tool and only pretend to be the other agent.

## The name of the command

The command is `circus`. In Herdr Core it is `hc`, and it was so in the fork until 2027. The same is true for the tag of messages, `<circus from="...">`. <!-- fork-rename: keep -->
The variables `HC_*`, the crates and the protocol keep their names, because running cores, older cores and the updates of Herdr Core need them.

- A core that starts gives its installed command the new name ([former_command.rs](../crates/herdr-core/src/former_command.rs)). An older core cannot do this in its update, because it knows only the former name.
- `herdr-core --version` answers with the former name, because older cores install only a program that does. `circus-core --version` and `circus --version` answer `circus`. So the installers and the app give an older core the new program under the file name `herdr-core`. <!-- fork-rename: keep -->
- [fork-rename.py](../scripts/fork-rename.py) renames the command in the files of the repository. CI runs it in its check mode. A line that needs the former name has the words "fork-rename: keep".

## Beside Herdr Core

Circus Core and Herdr Core work on one machine at the same time. Each has its own program file, folders and socket:

| | Circus Core | Herdr Core and Circus Core until January 2027 |
|---|---|---|
| Program on Linux | `~/.local/bin/circus-core` | `~/.local/bin/herdr-core` |
| Program on Windows | `%LOCALAPPDATA%\Programs\circus-core\circus-core.exe` | `%LOCALAPPDATA%\Programs\herdr-core\herdr-core.exe` |
| State, config and sockets | folders with the name `circus-core` | folders with the name `herdr-core` |
| Pipes of Windows | `circus-core-<user>-<session>` | `herdr-core-<user>-<session>` |

- [place.rs](../crates/herdr-core/src/place.rs) selects the names. An older Circus Core stays at the former place until no core, terminal or agent of it runs, such as after a restart of the computer. Then the next command moves the state, the config and the program.
- The former state folder keeps links to `agents` and to the folders in `files`, because the history and the terminals have full paths.
- A session in the former folder is of Circus Core if it has the folder `agents`. A program is Circus Core if its version has `-fork.` or if it answers `__is-circus-core`. `circus update` and the installers do not replace another program.
- Until the move, a Herdr Core in another folder reaches the socket of Circus Core.
- A release has each build in two archives ([fork_pack.py](../scripts/fork_pack.py)). `circus-core-<target>` has the program `circus-core`: people and the installers take it. `herdr-core-<target>` has the program `herdr-core`, because older cores look for both names there.
- The cargo package and its program are `herdr-core` too, so the updates of Herdr Core merge.

## Agent host

The fork contains the agent host of Circus, [`crates/agent-host`](../crates/agent-host/README.md). It is a part of the `herdr-core` program, but it runs as a child process of the core: a failure there does not touch the terminals. `circus agents connect` starts it when a client needs it ([commands](circus-commands.md)). It works on Linux, macOS and Windows; on Windows it needs no WSL. A core in WSL and a core on Windows can run side by side, each with its own agents and history. Its code is a crate of its own, so that merges from upstream seldom touch it.

[Extensions](extensions.md) add commands to `circus` in TypeScript. The agent host runs them, and `circus` gives it each command that it does not know itself. `circus --skill extensions` prints how to write one, from [a skill](../skills/circus-extensions/SKILL.md) and that page. `circus agents start` is such a command, so `cli_docs` takes its help from the script and needs Node.js.

## Isolated test environments

On Windows, set `HC_NO_REGISTRY_ENV=1` in the Core's environment to make new programs inherit the Core's environment instead of refreshing it from the user registry. Any non-empty value other than `0` enables this test-isolation switch; unset, empty and `0` retain the normal refresh. An implicitly started Core retains the switch, but its own startup environment is still rebuilt normally. Set the desired environment on an explicitly started Core when tests require exact scratch paths. The switch has no effect on Linux or macOS.

## Releases

The fork builds Windows and Linux for x86_64 and macOS for Apple silicon and Intel on GitHub. CI tests macOS only on Apple silicon. Linux builds target glibc 2.35 or later. The workflow waits for successful core CI on the exact release commit before creating a GitHub Release. The files for Windows get a [signature](windows-signing.md) as soon as the repository has a certificate. Without one, Smart App Control of Windows 11 blocks them where it is on. Each archive has a SHA-256 checksum asset. GitHub and HTTPS are trusted for both the archive and checksum; the checksum is not an independent signature. The program for macOS has only an ad hoc signature, without an account of Apple. The installer and `circus update` download it with `curl`, which sets no quarantine, so Gatekeeper does not check it. A program from a browser gets this check and does not start. After an update, macOS can ask again for a permission, such as for the microphone, because such a signature changes with each build. The bundle of Herdr Core is not published.

Install on macOS or Linux, including WSL:

```sh
curl -fsSL https://github.com/alexshpunt/circus-core/releases/latest/download/fork-install.sh | sh
```

Later, `circus update` updates it without stopping its terminals.

Install or update on Windows:

```powershell
powershell -c "irm https://github.com/alexshpunt/circus-core/releases/latest/download/fork-install.ps1 | iex"
```

The installer pins the checksum and archive to the same release. It stages and checks the binary before updating; an unchanged binary is not replaced. An update uses the installed core's `update --from`, preserving running terminals. `HC_INSTALL_DIR` sets a custom install directory; with that override the installer does not modify the user PATH. `HC_FORK_RELEASE_BASE` selects a pinned release mirror for testing.

`circus update` uses the fork's releases, not upstream. Each build has a version such as `0.1.21-fork.18.2`; its run and attempt number distinguish builds made from the same upstream version. The release takes this number from the built programs, and refuses when those of the systems have different numbers. Always repeat a release run with all jobs, never with only the failed ones: `gh run rerun <id>` without `--failed`. The latest manifest names the archive at one immutable release tag.

Older cores read the same `manifest.json`. They accept only the first address of the repository and the `herdr-core` archives in it, so the manifest keeps both. A core also accepts the name `circus-core` for each. When no core older than January 2027 is in use, the manifest can name the `circus-core` archives, and the `herdr-core` archives can go. `HERDR_RELEASES_URL` remains available for test mirrors using the upstream manifest layout.

The repository had the names `herdr-core` and `circus-herdr-core` before. The manifest keeps the first address, because older cores accept no other and GitHub redirects it. Never create another repository with one of these names: the redirect would end, and the installed cores would lose their updates.

## Roll back persistent state

Before running a previous core build, stop the current core cleanly with `circus server stop` and wait for it to exit. A clean stop folds terminal facts (such as turns and news), labels, and document changes into the files the previous build understands. A stop also ends the session's running programs. After a crash or force kill, start the current build first so it can recover the separate updates, then stop it cleanly before downgrading. If the stop logs a registry flush or document checkpoint error, resolve the storage problem and repeat the stop with the current build before downgrading. [The release check](../scripts/release-check/README.md) goes this way with each build: from the last release to the build, back, and forward again.

## Promotion

All work and hotfixes land in `develop`. There are no hotfix or release branches. The workflow "branch builds" builds each commit and then runs the job `release-check`, which uses the built core as Circus does ([what it checks](../scripts/release-check/README.md)). To release a commit of `develop` with a passed check, push it to `master`:

```sh
git fetch origin
git push origin <full SHA>:master
```

This is a fast-forward, never a merge or squash. The push starts the fork release workflow. Do not run a failed check again to see if it passes: find the cause first.

GitHub refuses each other commit. The ruleset `master: protect history` requires the checks `ci-ok` and `release-check` on the pushed commit, and forbids deletion and pushes that are no fast-forward. Nobody can bypass it. `master: restricted updates` lets only the GitHub App `alexshpunt-clanker` of the agents push. `master` does not require linear history, because `develop` has merge commits of upstream and of PRs.

The ruleset `develop PR only` requires a PR, and forbids deletion and pushes that are no fast-forward. Only the administrator of the repository can bypass it, not the App. It requires no check: GitHub also merges a PR with a failed `ci-ok`. Such a commit stays in `develop`, because `master` refuses it.

## Upstream synchronization

`fork-sync-upstream.yml` runs daily at 04:43 UTC and can be started manually on `develop`. It prepares an upstream `master` merge on an `automation/upstream-*` branch, runs core CI on the exact candidate SHA, then opens and merges a PR into `develop` if its head and the base remain unchanged. The PR merge creates a merge commit; the resulting `develop` commit runs its own CI and branch builds. It never pushes to `master` or force-pushes.

If upstream modifies the root `AGENTS.md` that the fork deleted, `scripts/fork-resolve-conflicts` keeps it deleted. If both sides extend `schema/hc.openrpc.json`, the resolver regenerates it from the merged code (`HC_UPDATE_SCHEMA=1` on the m0 schema test). Any other conflict stops the run and lists the conflicted files; the scheduled workflow runs no paid model. Resolve those conflicts by hand on a branch and review them through a PR.

Each update of Herdr Core brings the former name of the command and of the message tag back. So `scripts/fork-sync.py` renames both sides before it compares them, and a renamed line is no conflict. A plain `git merge` does not do this. For a merge by hand, run `python3 scripts/fork-sync.py prepare --branch automation/upstream-<name>` in a clean checkout of `develop`. If conflicts are left, it stops with the merge open. Resolve them, then commit.

Keep our code out of the files of Herdr Core, because each changed line there can become a conflict. Put it into a file or a crate of its own and call it from there, such as [viewers/fork.rs](../crates/herdr-core/src/viewers/fork.rs) for the viewers.

Candidate pushes and PR merges use the `FORK_SYNC_TOKEN` repository secret: a fine-grained personal access token of the owner, limited to this repository and `alexshpunt/herdr-app`, with Contents, Workflows, Actions and Pull requests write access and no expiration. The default `GITHUB_TOKEN` cannot push upstream commits that change `.github/workflows`. The candidate preparation job never holds the token: it hands the candidate to a fresh job as a git bundle.

When the merge, CI or a push fails, the run fails and `master` stays unchanged. A candidate PR can remain open for inspection if `develop` moved. A webhook receiver outside this repository alerts the owner: an email, the Linear issue "Upstream sync of alexshpunt/circus-core is failing" (opened, or commented while it is open) and a row in the GitHub Inbox of herdr-app-plugins. It matches the workflow by the word "upstream" in its name, so keep that word when renaming it, and it reads the cause from the failed steps' `::error::` annotations, which `scripts/fork-sync.py` prints. The repository needs no secret for alerts. Close the issue once a hand merge lands. Enable GitHub Actions for the fork. Disable the inherited upstream `release.yml` in this fork; it uses upstream signing and storage infrastructure, not the fork release path.

Windows CI and the fork release run on `windows-2022`: on the `windows-2025` image with Visual Studio 2026, MSVC 14.52's STL rejects the clang in zig 0.16 (STL1000) when ghostty builds simdutf.
