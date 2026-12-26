# Muse Code through its SDK

rein can run Muse Code through Meta's own SDK, `@muse-code/sdk` **1.4.6**, as well as through `muse acp`
(see [provider-catalog.md](../provider-catalog.md)). The driver is
`crates/rein-harness/src/sdk/muse.mjs`. The SDK has no agent in it: it starts the Muse Code CLI as
`muse serve`, one process per session, and speaks Meta's Muse Session Protocol to it.

## Before you start

- **Node.js 20 or later.**
- **`@muse-code/sdk` 1.4.6.** It has no dependencies.
- **The Muse Code CLI, 1.4.8 or later**, installed separately. rein checks the version each time it
  starts Muse and refuses an older one: before 1.4.8, Muse can't be told the permission level of a
  conversation it resumes.

When you add the agent, rein saves the absolute path of the `muse` executable on `PATH`. If it
moves, change `REIN_MUSE_COMMAND` on the agent. Use a native executable on Windows. rein turns off Muse's automatic update for the processes it starts.

## Sign in

Run `muse login` in a terminal, as the user that runs rein. The SDK has no sign-in of its own and can't
tell rein whether you are signed in: models are listed either way, and the first message fails with a
reason if you aren't.

`META_API_KEY` takes priority over that login and is billed as API use. This also applies to a key
that is in rein's own environment.

## Permission levels

| rein | Mode id | Muse | What happens |
|---|---|---|---|
| Auto-accept edits (default) | `accept-edits` | profile `:ask-me`, approval mode `promptUnmatched` | Asks before each part of a shell command that no saved rule allows, before a new network connection, and before writing to protected places. Commands run in Muse's sandbox. |
| Full access | `full` | profile `:unrestricted`, approval mode `allowAll` | Never asks. No sandbox. |

> **Edits inside the project folder don't ask, in either level.** Muse lets its own `write_file` and
> `edit_file` tools change files in the workspace in every approval mode. Reading files doesn't ask
> either.

- A session always opens in Auto-accept edits, also when it resumes one that had Full access. rein names
  the level each time it opens the conversation, sets the approval mode, and reads that mode back. If it
  differs, the session doesn't open.
- Changing the level restarts Muse and reopens the conversation, which takes a few seconds. It can't
  change during a turn. If the change fails, the session goes back to Auto-accept edits.
- If Muse changes the approval mode by itself, rein stops it.
- You can allow once, allow for the session when Muse offers it, or reject. "Always allow in this
  workspace" isn't offered, because it saves a rule on disk. Rules you saved in Muse yourself still apply.
- With no turn running there is nobody to ask, so a request is refused. If you stop a turn while it waits
  for an answer, the request is refused too.
- rein doesn't write to Muse's settings file.
- `MUSE_PERMISSION_PROFILE_FAIL_OPEN` isn't passed on to Muse.

### Workspace trust

rein doesn't pass `--trust-workspace`, so in Auto-accept edits your own trust choice in Muse decides. In a
folder you haven't trusted there, Muse doesn't load the project's `AGENTS.md`, rules, skills or hooks. From
1.4.15 it also doesn't start the MCP servers you configured, and that may include the ones rein adds. To
trust a folder, open it once with `muse`.

Full access treats the folder as trusted for that run.

## What works

- **Streamed text and reasoning summaries**, tool calls with command output, the to-do list as the
  thread's plan, context use, and tokens for each model call.
- **Text, embedded text files and images.** A linked file is sent as its path, for Muse to read. Audio and
  other embedded data fail with a reason.
- **Models** come from the CLI. A new session uses the one the list marks as default.
- **MCP servers** over HTTP and stdio, for the session only. If one can't be reached, the turn goes on
  without it. SSE servers are refused.
- **Resume** continues a conversation saved on this computer. An unknown id is an error.
- **Stop** interrupts the turn. If agents it started are still working, or Muse doesn't stop within 15
  seconds, rein ends the process. Your next message reopens the conversation.

A turn stays open while Muse's agents and workflows run, and for up to three seconds more in case Muse
reports on them. A command in the background, such as a dev server, doesn't hold it open. If Muse starts a
turn by itself at another time, rein stops it.

## Limits

- **History isn't replayed** on resume. Muse continues the conversation, and rein shows its own copy.
- **Muse can't ask you a question with choices.** rein turns those dialogs off, and Muse asks in its reply.
- **Reasoning effort can't be chosen.** Your Muse default applies.
- **Agents show as one row** with their task and result. Their messages, tool calls and tokens don't show.
- **Cost** isn't reported, only tokens.
- **Automatic retries** of a model request aren't shown.
- **A usage limit** arrives as an ordinary error, without its reset time.
- Files written whole show no line counts, because Muse doesn't send the old text.
- Adding to a running turn, forks, rewind, video input and compacting on request aren't implemented.

## Credentials

rein doesn't read or show what Muse prints to its error output. It replaces `META_API_KEY`, MCP headers and
MCP variables with `[redacted]` in errors, tool calls and command output. The model's own streamed text isn't
checked, and neither is a secret rein doesn't know, such as a password in a file the agent prints.

Commands the agent runs inherit the environment of the agent, `META_API_KEY` included.

## Compared with T3 Code

T3 Code uses the same SDK version, the same two permission profiles and approval modes, and the same way of
restarting Muse to change the level. They differ here:

- T3 Code always passes `--trust-workspace`, and `--disable-sandbox` in full access. rein passes neither;
  Muse's `:unrestricted` profile already turns the sandbox off.
- T3 Code offers Muse's "always allow" choice, and an Auto level where Muse's own reviewer decides.
- T3 Code ignores a `META_API_KEY` from the server's environment.
- T3 Code also has questions with choices, reasoning effort, compacting, adding to a running turn, usage
  limits and a separate thread for each agent.

## Not verified

This driver was written from the SDK's published types and code, Muse's documentation and changelog, and T3
Code's recordings of Muse 1.4. It hasn't been run, with or without an account. Check these first:

- Both levels, with an edit, a command and a write outside the folder.
- A conversation that had Full access, resumed in Auto-accept edits.
- rein's MCP tools in a folder Muse doesn't trust.
- Whether Muse remembers a level chosen over the protocol as the default for your own new sessions. Its
  changelog says permission selections are remembered, but not whether that includes these.
- Stop while an agent works, and the next message after it.
- Windows, where rein needs a native Muse executable.

## Sources

- [`@muse-code/sdk` 1.4.6](https://www.npmjs.com/package/@muse-code/sdk/v/1.4.6)
- [The SDK's repository](https://github.com/meta-models/muse-code-sdk)
- [Muse Code permissions](https://dev.meta.ai/docs/muse-code/permissions),
  [sign-in](https://dev.meta.ai/docs/muse-code/auth) and
  [changelog](https://dev.meta.ai/docs/muse-code/changelog)
- [T3 Code's Muse provider](https://github.com/pingdotgg/t3code/tree/main/packages/provider-muse)
