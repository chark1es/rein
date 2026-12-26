# Cursor through its SDK

rein can run Cursor's local agent through Cursor's own TypeScript SDK, `@cursor/sdk` 1.7.0. The driver
is `crates/rein-harness/src/sdk/cursor.mjs`. This is separate from the
[`cursor-agent acp` provider](../provider-catalog.md), which runs Cursor's CLI.

The agent works on this computer, in the thread's folder. Cursor's cloud agents aren't used.

## What you need

- **Node.js 22.13 or later.**
- **`@cursor/sdk` 1.7.0** with its optional package for your system: macOS and Linux on arm64 or x64, or
  Windows on x64.
- **A Cursor account that can run agents**, and one of these:
  - `CURSOR_API_KEY` set for this agent. A fine-grained key needs the `cli:session` scope.
  - The SDK's own browser sign-in. It creates an API key that expires after 90 days and saves it in
    `~/.cursor/sdk/auth.json`. From the folder that holds the installed SDK, run:

    ```sh
    node --input-type=module -e 'import { Cursor } from "@cursor/sdk"; await Cursor.auth.login()'
    ```

Signing in with `cursor-agent login` doesn't sign in the SDK.

## Permission levels

A session opens in Plan, the most restricted level, until rein sets the thread's level. Resuming does
the same. rein passes the level to the SDK each time it opens the agent and never writes it to your
Cursor settings.

| Id | Level | What happens |
|---|---|---|
| `plan` | Plan | Reads and searches files and writes a plan. |
| `full` | Full access | Never asks. No sandbox. |

Changing the level closes the agent and opens it again with the same conversation. Commands it left
running in the background stop. The level can't change during a turn.

### Plan

The shell, file writes and deletions are switched off on this computer, not only in the prompt. MCP
servers aren't started, so rein's own tools aren't available either. Your personal Cursor rules, skills
and plugins aren't loaded.

Cursor can run some commands, edits and MCP tools without an approval callback. For that reason,
rein does not offer Approval required for Cursor.

### Full access

Everything in `.cursor`, your own settings and your team's settings is loaded, including hooks, rules and
MCP servers.

## What works

- **Text, reasoning, tool calls and command output** stream into the thread. To-dos become the thread's
  plan.
- **Images:** PNG, JPEG, GIF and WebP. Text attachments are sent in full. Other files are sent as a path.
  Audio and other embedded data are refused with an error.
- **Models** come from your account. A model with variants, such as reasoning levels, is listed once with
  Cursor's default and once per other variant, as `model[parameter=value]`.
- **Usage** is reported at the end of a turn, and context use after each model call. The size of the
  context window is known only for models with a `context` parameter.
- **Stop** cancels the run.
- **Resume** continues a conversation saved by the SDK for the same folder. An unknown id is an error, and
  so is a cloud agent's (`bc-…`).

## Limits

- **History isn't replayed** on resume. The SDK continues the conversation, and rein shows its own copy.
- **A turn stopped very early** may be missing from Cursor's side of the conversation, because the SDK
  saves a turn from its first checkpoint.
- **Web searches, web fetches and some other tools don't appear** in the thread. The SDK doesn't report
  them.
- **Files the agent reads** are shown by name and line count, not by content.
- **Questions from the agent** and MCP sign-in aren't available. The SDK declines them.
- **Cost** isn't reported, only tokens. Usage for a stopped turn isn't recorded.
- If another program is using the same agent or a stopped run is still closing, wait for that run to
  finish before sending another message.

## Credentials

The driver uses only `CURSOR_API_KEY` or the SDK's own sign-in for Cursor. It removes both
`CURSOR_API_KEY` and `GROK_BUILD_API_KEY` from its environment before loading the SDK, so commands
don't inherit them. It replaces the Cursor key, MCP request headers and MCP variables that look like
credentials with `[redacted]` in what it shows. A secret split across two pieces of streamed
text isn't caught, and neither is one rein doesn't know, such as a password in a file the agent prints.

## Compared with T3 Code

T3 Code uses the same SDK version. The driver matches it in how it selects models, loads settings and
runs with Full access. They differ here:

- rein offers Plan and Full access. Cursor's automated approval decisions do not map to a human approval.
- T3 Code patches the SDK, partly to load rules from parent folders. rein uses the published package.
- Adding to a running turn, rewinding and showing subagents as threads aren't implemented here.

The SDK's behavior was read from the types, README and code of the published 1.7.0 package. The driver
hasn't been run against a Cursor account. Check the approval behavior again before changing the pinned
version.
