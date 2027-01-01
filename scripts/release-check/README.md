# Release check

This check uses a built core as Circus does. It needs Linux with Node.js 22 or later, and no build of Circus. It runs for each commit in the workflow [branch builds](../../.github/workflows/windows-build.yml), and [`master` takes only a commit that passed](../../docs/FORK.md#promotion).

```sh
node scripts/release-check/check.mjs target/release/herdr-core
```

It takes about 15 seconds. The core runs for a user of its own in a new folder in `/tmp`, so it does not touch your core. After a failure, the check prints the logs of the core and of the agent host.

| Step | What must be true |
| --- | --- |
| Install | The installer installs the last release from GitHub, and it starts |
| Work | Pi, Codex, Claude Code and OpenCode each start a turn in a chat |
| Update | After the update to the candidate, the same terminal and the same agents still run, and the agents go on with their turns. The command is `circus`, and no other one is left |
| Message | A chat gets a message of `circus send` and answers |
| Helper | An agent starts another one with `circus agents start`, hears of its end and reads its answer |
| Files | A window reads a folder, all names in it, and a file |
| Crash of the host | A new host starts, and the agents still run |
| Crash of the core | The next command starts a new core, and the terminal and the agents still run |
| Power cut | Everything ends at once. The chat still has its history and goes on |
| Data | The last release makes a list, a clown, records, tasks and a history of 20,000 messages. All of it is there after the update, also while the search index is made |
| Way back | The last release starts again on the data of the candidate and shows the new data too. Then the candidate starts once more |

## Limits

- The data check writes the old messages straight into the database of the last release, in the form of a message that this release wrote. `OLD_MESSAGES` changes their number.
- The agents are [stand-ins](../../crates/agent-host/tests) that call no model. The check does not find a change in a real agent.
- It does not start Circus itself. It talks with the core in the same way, through `circus agents connect`.
- On Windows, only [the installer and an update with a running terminal](../test-fork-install.ps1) are checked. The agents run there too, but only [the tests of the agent host](../../crates/agent-host/tests) check them, in CI.
