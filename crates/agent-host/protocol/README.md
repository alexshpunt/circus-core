# Message format

All agents speak one format inside the product: ACP v2 with our additions.

## Pinned release

[acp-v2](./acp-v2) is our copy of one release of the [ACP v2 schema](https://agentclientprotocol.com/protocol/v2/overview). [release.json](./acp-v2/release.json) names the release and the checksums of its files.

| File | Content |
| --- | --- |
| `types/` | One file per type. A type longer than 1,000 lines is a folder with one file per variant |
| `method-types.json` | The types of the request, result or notification of each method |
| `methods.json` | All methods, including the unstable ones |
| `methods.stable.json` | Only the stable methods |
| `root.json` | The rest of the schema |

We pin the unstable schema, because it contains the stable one and marks its additions with **UNSTABLE**. To move to another release, run this command and read the diff:

```bash
node crates/agent-host/protocol/pin.mjs schema-v2.0.0-beta.9
```

## Rules for additions

1. Use the standard first, then an unstable part of it, then an addition of ours.
2. Never change the meaning of a standard field.
3. An addition is a method with the prefix `_app.circus/` or a key of `_meta` with the prefix `app.circus/`. ACP reserves all other names. The prefix must be a domain that we control, so it changes if we choose another domain.
4. An agent announces each addition in its capabilities. The interface does not offer what the agent did not announce.
5. Additions of other vendors go through unchanged.

## Differences between the agents

The same [scenarios](../README.md#scenarios) ran on 2026-12-25 with `codex-acp` 2.18.0, `claude-agent-acp` 0.119.2, Pi with the extensions of the user and OpenCode 2.6.7. All four follow the schema. This is what they do differently inside it:

| What | Codex | Claude Code | Pi | OpenCode |
| --- | --- | --- | --- | --- |
| A message during an answer | Waits for its end | Waits for its end | Waits, or steers if the user chose it | The same as Pi |
| A message during a tool call | Goes in at once. The command moves to the background | Goes in after the call | Waits, or steers if the user chose it | The same as Pi |
| `$/cancel_request` for a message sent during a tool call | Too late | Works while it waits | Works while it waits | Works while it waits |
| A stop during a command | Tool `failed`, exit code -1. A command in the background continues | Tool `cancelled`. The output becomes a text for the model | Tool `completed` with the terminal extension, and the command continues | Tool `cancelled` |
| Status of a running command | `in_progress` | `pending`, `in_progress` after 30 seconds | `in_progress` | `in_progress` |
| Output of a command | Terminal. The live chunks can lack the start, the final output is complete | Terminal. The final output is the text for the model, such as "Exit code 3" | Text in the content of the tool call | Text, only after the end of the command |
| Diff of a changed file | Yes | Yes, before the permission too | Only from the built-in `edit` | Yes |
| Refused permission | The work ends as `cancelled` | The agent continues | Pi has no permissions | The work ends as `cancelled` |
| When it asks for a permission | A mode in the options | A mode in the options | Never | Only its own settings file decides |
| Question to the user | Only in the plan mode | Yes | Dialogs of extensions. One that needs the terminal interface fails | Yes. No field is required |
| `requires_action` | Yes | Yes | No, only the open request | No, only the open request |
| Subagents | `subagent_update`, `session_message` | The same | Pi has none. Extensions add them as plain tools | `subagent_update`, only while a prompt runs |
| Work in the background | Listed in `state_update`. The agent stays idle at its end | Listed. The agent starts to work again by itself | Pi does not tell it. The host lists the background terminals of Pi that Herdr Core knows. An extension can start the work again | Not listed. The agent writes its answer while its state is `idle` |
| User message | `user_message_chunk` live | `user_message` | `user_message` | `user_message`. Its ID is different in the replay |
| Tokens | `token_usage` for each model call | `usage` when it gets idle | `token_usage` for each model call | `token_usage` once for each prompt |
| Fork | Default model and a new title | Settings of the parent, title with "(fork)" | Settings of the parent | The model of the parent, title with "(fork #1)" |
| Options after a restart | Stay | Stay | Stay | The model stays, the effort goes back to the default |
| Title from the interface | Yes | Yes | Yes | No |
| Summary of a compaction | No | Yes. Its ID is different in the replay | Yes | Yes, live as it is written |

Rules for the interface that follow from this:

1. An open request to the user means that the agent waits, with or without `requires_action`.
2. `pending` can mean that the tool already runs.
3. An idle agent can start to work without a message of the user. OpenCode does not even say that it works.
4. After a fork or a restart the interface compares the options with the ones before and sets them again.
5. A stop of an idle session gets no answer.

## What ACP v1 needs

The [ACP v1 converter](../src/acp_v1) turns an agent of version 1 into one of version 2. Checked with OpenCode 2.6.7.

| ACP v1 | ACP v2 |
| --- | --- |
| `session/prompt` answers when the work ends | The answer comes at once with the ID of the message. `state_update` shows the work and its end |
| A user message has no ID while the session is live | The converter makes one: `user-…` |
| One prompt at a time | The other prompts wait in the converter. `_app.circus/queue` shows them, and `$/cancel_request` takes one back |
| `_session/steering` of OpenCode | `session/prompt` with `app.circus/delivery: steer`. If the work ended in the meantime, the message becomes a normal prompt |
| `session/load` | `session/resume` with `replayFrom: start` |
| `tool_call`, `tool_call_update` | `tool_call_update` |
| Old and new text of a file | A diff in the format `git_patch` |
| An interrupted call is `failed` | `cancelled`. OpenCode marks it in its own data |
| `plan` | `plan_update` |
| Tokens in the answer of the prompt. The cache and the thoughts are counted apart | `token_usage`. The input includes the cache, and the output includes the thoughts |
| Updates of a subagent come in the session of its parent | They go to the session of the subagent. Its state becomes unknown when the prompt ends |
| A retry in `_meta` of `session_info_update` | `notice` |

ACP v1 cannot fork from an answer or a message, and OpenCode cannot take a title. OpenCode does not say when it takes a steering message. If one arrives at the very end of the work, it can [wait for the next prompt](https://github.com/anomalyco/opencode/issues/69527).

## What Pi needs

The left column is Pi RPC, checked against Pi 1.11.0. The [Pi converter](../src/pi) does what these tables say.

### Covered by the standard

| Pi RPC | ACP v2 |
| --- | --- |
| `prompt`, `message_*`, `tool_execution_*` | `session/prompt`, message and tool call updates |
| `queue_update` for messages from our interface | `session/prompt` stays without an answer until the agent takes the message. The open requests are the queue |
| `clear_queue`, then `abort` | `session/cancel`. It drops the waiting messages and stops the work |
| `agent_start`, `agent_settled` | `state_update`: `running`, `idle` |
| Extension dialogs `select`, `confirm`, `input` | `elicitation/create` with a form |
| End of a dialog by its `timeout` | `$/cancel_request` from the agent |
| Extension `notify`, retry events | `notice` |
| `compaction_*`, `compact` | `compaction_update`, the command `/compact` in `available_commands_update` |
| Model, thinking level, queue modes, automatic compaction | Session config options |
| `get_commands` | `available_commands_update` |
| `session_info_changed`, `set_session_name` | `session_info_update`, `session/set_title` |
| `get_session_stats` | `usage_update`. [What fills the context](#what-fills-the-context) goes another way |
| `get_entries` | `session/resume` with `replayFrom: start` |

### Covered by the unstable part

| Pi RPC | ACP v2, unstable |
| --- | --- |
| `fork` from a message of the user | `session/fork` with a cursor from `cursor_update`. The new session ends before the message |
| `fork` of an extension after any entry, through our bridge | `session/fork` with the cursor after an answer |
| `clone` | `session/fork` without a cursor |
| Tokens of the whole session | `usage_update` with `cumulativeUsage` |

### Additions of ours

| What | Why the standard is not enough | Addition |
| --- | --- | --- |
| Steering or follow-up | ACP lets the agent choose when a waiting message goes in. In Pi the user chooses | `_meta` key `app.circus/delivery` of `session/prompt`: `steer` or `follow_up` |
| Take back one waiting message | `$/cancel_request` is best effort in ACP | Capability `app.circus/withdraw`: the agent promises to honor it. Pi can only clear the whole queue, so the converter clears it and sends the other messages again |
| Message after the work, for each agent | Only Pi has a queue for it, and no agent lets the user change a message that waits | The host keeps the message itself, see [Messages that wait in the host](#messages-that-wait-in-the-host) |
| Waiting messages from an extension or a terminal | Only the sender of a request sees it | Notification `_app.circus/queue` with the complete queue |
| Session tree with abandoned branches | A replay contains only the active branch | Request `_app.circus/session/tree` |
| Extension `setStatus`, `setWidget` | A notice is one event, not a line that stays and changes | Notifications `_app.circus/status`, `_app.circus/widget` |
| Extension `set_editor_text` | ACP does not touch the draft of the user | Notification `_app.circus/draft` |
| Extension `editor` | A form field has one line by default | `_meta` key `app.circus/multiline` of the field |
| Messages of an extension (`customType`) | ACP has no kind for them | `_meta` key `app.circus/customType` of the message |
| Message that an extension wrote in the name of the user | ACP does not tell who wrote it | `_meta` key `app.circus/fromExtension` of the message: `true` |
| `source` of a command: skill, prompt or extension | A command of ACP has no kind | `_meta` key `app.circus/source` of the command: `skill`, `prompt` or `extension` |
| Size, price and images of a model | An option of ACP has only a name and a description | `_meta` key `app.circus/model` of each option of the setting `model`: `size` of the context in tokens, `input` and `output` in dollars per million tokens, and `images`: `true` or `false`. A fact that the agent does not tell is absent |
| Arguments of a call while the model writes them | ACP has only the complete `rawInput` | `_meta` key `app.circus/inputChunk` of the tool call: the next part of the JSON text. The complete `rawInput` replaces all parts |
| Reason of a compaction | ACP does not tell who or what started it | `_meta` key `app.circus/compactionReason` of `compaction_update`: `manual` if the user asked for it, `threshold` or `overflow`. Pi says `manual` also when an extension asked, and then the key is absent. Pi does not store the reason, so its own replay has none |
| Task after a compaction | ACP has no text for the model that the user did not write | An agent that goes on with its work gets its task in a message `<circus from="Task">…</circus>` after its first tool call. An agent that rests gets it at the end of the next message of the user. The window gets that message without the task, and the `_meta` key `app.circus/taskAgain` of `user_message` or `user_message_chunk` holds the Markdown text |
| Size before a compaction and the first message that stays | ACP has only the summary | `_meta` keys `app.circus/tokensBefore` and `app.circus/firstKept` of `compaction_update`. The second one is the ID of a message or a call. It comes some moments after the end, because the event of Pi names only a stored entry |
| Tool duration | ACP does not report it | `_meta` key `app.circus/durationMs` of the tool call |
| Calls of a script | ACP has no call inside of a call | `_meta` key `app.circus/parentToolCallId` of the inner call: the ID of the call that runs the script. The other agents do not tell these calls, so a tool of ours tells them with [`POST /calls`](../README.md#requests) |
| Time of an old message | A replay comes at once, without the original times | `_meta` key `app.circus/time` of each update in a replay |
| Folder of a session that moves, such as with Teleport | ACP has one `cwd` for the life of a session | `_meta` key `app.circus/folder` of the answer that opens the session, and of `session_info_update` after each move. The converter finds it in the header of a new session file |
| Sessions on disk | The RPC mode of Pi has no list | `session/list` with `cwd` asks the session manager of Pi. Without `cwd` it has only the open sessions, because Pi reads each file for a list |
| Voice messages | `session.prompt.audio` stands for all sessions of an agent. In Pi an extension gives the sound to the model, so it depends on the session and its model | `_meta` key `app.circus/audio` of the answer that opens the session, and of `session_info_update` after each change: `true` or `false`. It counts more than `session.prompt.audio`. The converter keeps the recording as a file, and the message shows it as a `resource_link` |
| Terminal in the background | ACP does not tell its name, its machine and its times, or which call started it | `_meta` key `app.circus/background` of `terminal_update`: `name`, `machine` (`null` for the one of the host), `program` (what runs in it now), `toolCallId`, `startedAt` and `endedAt`. The key also says that the terminal is not a part of the conversation. The output is not in the updates, because a server can print for days: `GET /terminals/<id>/output` returns its end as plain text |
| `bash` command of the user | A terminal in ACP belongs to the agent | Request `_app.circus/session/shell`. The output uses `terminal_update` |

### Login

ACP has the state of the login, `auth/status` and `auth/status_update`, and the request `auth/login`. A request that needs an account fails with the error `-32000`. The host changes three things:

| What | What the host does |
| --- | --- |
| Login with a command of the agent, the type `terminal` in `authMethods` | Claude Code has only this one. The host promises `auth.terminal` to the agent, but the interface gets the method with the type `agent`. On `auth/login`, the host runs the command. It answers when the command ends, and `$/cancel_request` ends the command. The host keeps nothing that the command prints, because the address of the login is a secret. The next login takes the place of one that still waits. After a login, the host sends `auth/status_update` with the state `authenticated`, because the agent did not see it |
| Key of the user in `_meta` of `auth/login` | The journal gets only the `methodId`. The capability `app.circus/secretLogin` in `_meta` of `auth` promises this |
| Pi without a login | Pi has no state, no login and no code for it. The converter knows the error of a refused prompt by its words and gives it the code `-32000` |

The process without a session does the login. A session that starts after it has the account. Claude Code also reads the account again before each turn.

### Messages that wait in the host

The capability `app.circus/outbox` of the session in the answer to `initialize` says that the host can do this. It works for all agents in the same way.

| Message | What it does |
| --- | --- |
| `session/prompt` with the `_meta` key `app.circus/delivery`: `queue` | The host keeps the message until the work ends. Messages go one by one, and the answer comes when the agent has the message. With the key `app.circus/before`, the message takes the place before the one with this request ID |
| Notification `_app.circus/outbox` | The complete list of what waits in the host: `sessionId`, `isPaused` and `prompts` with `requestId`, `prompt`, `delivery` (`steer` or `queue`) and `isHeld`. A message for the next step that the agent has already is not in it. The host sends the list after each change and after each `session/resume` |
| Request `_app.circus/outbox/send_now` | Interrupts the work and gives the agent this message first. The others go on to wait |
| Request `_app.circus/outbox/hold` | The user edits the message. It waits with all messages behind it |
| Request `_app.circus/outbox/release` | The end of the edit. `prompt` has the new content, if there is one |
| `$/cancel_request` | Takes the message out. Its request gets the error `-32800` |
| `session/cancel` with the `_meta` key `app.circus/keepWaiting`: `true` | Stops the work and keeps the messages. `isPaused` stays `true` until the user sends a message. Without the key, each message that waits gets the error `-32800` |

The three requests have `sessionId` and `requestId`. They fail if the agent took the message already. Codex and Claude Code do not give a message back, so `hold` works there only for messages that wait in the host.

The next host goes on with the messages. After a new start of the machine they are paused, so that no work starts by itself.

### What fills the context

ACP has only the total: `used` and `size` of `usage_update`. The parts have the text of the whole conversation, so no update carries them. A window asks for them with `GET /agents/{id}/context?session=…`. The answer is `null` if the agent tells only the total, or if it does not run.

Checked on 2026-12-30:

| Agent | Total | Sizes of the parts | Text of the parts | Where it comes from |
| --- | --- | --- | --- | --- |
| Pi 1.12.0 | Yes | Estimates | Yes | Our [bridge](../src/extensions/circus-context.js) reads the projection of the session, `buildSessionProjection`, and adds what the extensions changed in the last request |
| Claude Code 2.1.358 with `claude-agent-acp` 0.119.2 | Yes | Estimates | Yes, but not of hidden thinking | The host reads the last request from [the transcript of the session](#the-transcript-of-claude-code) |
| Codex, `codex-acp` 2.18.0 | Yes | No | No | `thread/tokenUsage/updated` of its app server has only counts of tokens by input, output and cache |
| OpenCode 2.6.7 | Yes | No | No | `usage_update` of ACP v1 |

The answer for Pi is `{used, size, parts: [{kind, items: [{name, role, detail, tokens, text, requestOnly, source}]}]}`:

- `kind` is `prompt`, `tools`, `files`, `skills`, `talk` or `results`. A kind without items is missing. The items are in the order of the context.
- `role` is there for messages: `user`, `assistant`, `thinking` or `summary`. `detail` is a short text for one line, such as the path that a tool read. `text` is what the model gets. It is empty for a picture alone and for thinking that the provider hides.
- `used` is the total of `usage_update`. It is `null` between a compaction and the next answer.
- `requestOnly` is there for an item that the last request had in another way than the session: `added`, `changed` or `removed`. A removed item has its stored text and no tokens, because the model did not get it. The next request can be different.
- `source` tells who made the change, if somebody knows it. `Circus` puts the words of a recording in its place. A message of an extension has its `customType` as the `name`. Pi does not tell who made the other changes, so an added text without a type has the name `An extension`.
- `tokens` are estimates. The provider counts only the whole and the thinking, so Pi and the bridge take four characters for a token and a fixed size for a picture. Then the bridge scales all sizes by one factor, so that their sum is `used`. Without `used` they stay as they are.

How the report about Pi comes near to what the model gets:

- Tools that Pi hides from the model are not in it, such as those that only scripts can call.
- Hidden thinking has the size that the provider counted, `usage.reasoning`, and the scaling leaves it as it is. If the estimates alone are larger than the total, the scaling includes it. OpenAI Completions counts thinking that does not come back to the model, so there only the visible text counts.
- Thinking of another model and answers that failed or were stopped are not in it, because Pi does not send them.
- The bridge compares each request with the session in the event `context_with_system`, and keeps only the changes in memory. Before the first request after a start of Pi there are no changes to show. A change ends when its message leaves the session or changes there, such as with a compaction.
- An extension can force a whole prompt. The bridge finds the sections of Pi in it by their tags: a section with another text is `changed`, and the text outside of the known sections is `added` by `An extension`. A section without its end tag counts as `removed`, and its text goes to `An extension`.
- Pi runs an extension of `--extension` before all others, and it has no way to come last. So the bridge sees all changes of `context` and of `before_agent_start`, but not those that another extension makes in `context_with_system` or `before_provider_request`.

#### The transcript of Claude Code

Claude Code writes each request to the model into `projects/<folder>/<session>.jsonl` in its config folder, `~/.claude` or `CLAUDE_CONFIG_DIR`. The [reader](../src/context/claude/mod.rs) works only when a window asks. The report has these differences from the one of Pi:

- `size` is `null`, because the transcript does not have it. The window knows it from `usage_update`.
- The report ends with the last answer that has a count of tokens. Results after it are not in the context of a model yet.
- The text of hidden thinking is empty. Its size is the count of the provider if the transcript has it, or else an estimate from the length of its signature.
- A tool that loads on demand is in the report only after it was loaded. Before that, only its name is in the context.

The answer is `null` in these cases, and the window shows only the total:

- A part of the request is missing. A list with holes would look complete.
- The transcript does not have the records. Claude Code writes them since 2.1.300. They are not documented, and `CLAUDE_CODE_ELEGANT_MEADOW=0` turns them off.
- The conversation was compacted or rewound, and there is no request after that.

A transcript can have hundreds of megabytes, and the context is at its end. So the reader takes the last 16 MB first and the last 256 MB only if something is missing. To see if a new version of Claude Code still writes what the reader expects, run the test `own_transcripts_are_complete` on a machine with transcripts: `cargo test -p agent-host --lib own_transcripts -- --ignored --nocapture`. It prints only numbers.

`getContextUsage` of its SDK is not used: it has no texts, and its first call sent 26 requests to the token counter of the provider.

### Not converted

- `export_html`, `get_last_assistant_text`, `cycle_model`, `cycle_thinking_level`: the interface does this without the agent.
- `setTitle`: it names a terminal window, and there is none.
- `turn_start`, `turn_end`: the messages and tool calls show the same.
- `toolcall_delta`: ACP has no field for unfinished arguments. The call appears at its start and gets its arguments when they are complete.
- `set_auto_retry`: Pi does not report the current value, so the interface cannot show a correct switch.
- `entry_appended` of the type `custom`: an extension stores data of its own.

The state `requires_action` is not sent. An open `elicitation/create` shows that Pi waits for the user.

### Rewind

The host declares `session.rewind`, so the agents tell with `capabilities.rewind` where `session/rewind` works.

- Claude Code and Codex do it themselves. Claude Code does not go back to a place before its newest compaction, and Codex only goes back in threads with a paginated history. Neither has a place before the first message of a session. OpenCode has no rewind in ACP v1.
- Pi RPC has no command to move inside the tree of one session. Our bridge extension does it with `navigateTree`, and the file of Pi keeps the old branch. Only the places before a message of the user have the capability. A Pi with an older bridge has none.
- Pi keeps its new place only in memory until the next message. If its process ends before that, the old branch is back.
- Files stay as they are. In Pi, commands in the background go on too, although ACP wants the agent to stop them: the user sees them and can stop them.
- Our history deletes the rewound part, also the data that extensions stored in it.
