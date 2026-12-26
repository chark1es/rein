# GitHub Copilot SDK

rein can run GitHub Copilot through GitHub's own SDK, `@microsoft/copilot-sdk` **2.0.16**, as well as
through `copilot --acp` (see [provider-catalog.md](../provider-catalog.md)). The driver is
`crates/rein-harness/src/sdk/copilot.mjs`. It starts one Copilot runtime per session as a child
process.

## Before you start

- Node.js 20.19 or later in the 20 line, or 22.12 or later.
- The SDK at exactly 2.0.16, **with its optional dependencies**. The runtime is in a package for your
  platform, such as `@microsoft/copilot-sdk-linux-x64` (about 270 MB unpacked). An install that omits
  optional packages has no runtime. You don't need the Copilot CLI to run threads.
- A GitHub account that can use Copilot.

`COPILOT_CLI_PATH` replaces the packaged runtime with another one. rein doesn't check that one's
version.

## Sign in

rein doesn't sign in for you and doesn't read your token. The runtime uses the first of these it finds:

1. A dedicated `COPILOT_GITHUB_TOKEN` supplied for Copilot. rein leaves `GH_TOKEN` and
   `GITHUB_TOKEN` out of the spawned runtime to avoid accidentally selecting another account.
2. The login saved by `copilot login`, which needs the CLI (`npm install -g @github/copilot`). For
   GitHub Enterprise Cloud with data residency, add `--host HOSTNAME`.
3. The GitHub CLI's login (`gh auth login`).

`COPILOT_HOME` moves Copilot's folder from `~/.copilot`.

## Permission levels

| rein | Mode id | Copilot | What happens |
|---|---|---|---|
| Approval required (default) | `ask` | `manual` | Reads inside the project folder run. Everything else asks: edits, every command (also read-only ones), URLs, MCP tools, and any path outside the folder. |
| Full access | `full` | `allow-all` | Runs without asking, except where company policy or Copilot's sandbox needs a person. Those still ask. |

- A session always opens in Approval required, also when it resumes one that had Full access. rein
  reads the level back from Copilot and doesn't open the session if it differs.
- If Copilot refuses Full access, for example because of a company policy, the change fails with a
  reason and the session stays in Approval required.
- If Copilot changes the level by itself, rein goes back to Approval required.
- You can allow once or reject. Copilot's "allow for this session" and "always allow" aren't offered,
  and approvals saved in the CLI aren't used.
- With no turn running there is nobody to ask, so a request is denied.
- The level isn't written to your Copilot settings.

`COPILOT_ALLOW_ALL` and `COPILOT_ASSISTED_APPROVAL` aren't passed on to Copilot.

### What a project can't start

In either level, rein keeps these off, because Copilot runs them without asking:

- MCP servers from the project's files, its agents or a plugin
- the project's hooks, extensions and language servers
- scheduled prompts

`AGENTS.md` and Copilot's instruction files are still read.

### What applies from your own setup

Company policy, your own MCP servers and hooks, and from `settings.json` your sandbox, denied URLs and
disabled skills. A hook of your own that answers permission requests also answers them here.

## What works

- Streamed text and reasoning, tool calls with live command output, diffs and images, the task list,
  the thread title, context use, and tokens for each model call, subagents included.
- Text, embedded text files, linked files and folders, and PNG, JPEG, WebP and GIF images. Any other
  input fails with a reason, and so does an image for a model that doesn't take images.
- Choosing a model from the ones your account has. Models your organization turned off aren't listed.
- Resuming. The conversation has to be on this computer and not open in another program.
- Stop, which also ends Copilot's background agents. If Copilot doesn't stop within 8 seconds, rein
  ends its process, and your next message reopens the conversation.

A turn stays open while a background agent works. A background command, such as a dev server, doesn't
hold it open. When such a command ends later, rein stops Copilot from acting on it until your next
message.

## Limits

- Changing to a model that can't hold the conversation makes Copilot summarize it first. That costs a
  model request.
- Reasoning effort, context size and Copilot Fusion tiers can't be chosen. A model change goes back to
  that model's own effort.
- Your own models (`providers.json` or `COPILOT_PROVIDER_*`) aren't listed, and a GitHub login is
  always needed.
- Copilot can't ask you a question with choices, show a form, or ask for a password. Its plan and
  autopilot modes aren't offered. An MCP server that needs a browser sign-in has to be signed in from
  the CLI first.
- Subagents' tool calls show in the thread, but their messages don't.
- rein has no cost for these threads. Copilot reports its own billing units, not money.
- A session closed before its first message may not be saved, so it can't be resumed.
- Several of the SDK calls this uses, permission rules among them, are marked experimental by GitHub.
  Check them again before changing the pinned version.

## Compared with T3 Code

T3 Code uses the same SDK version, with a small patch to it and an installed `copilot` CLI. rein uses
the package as published, with its own runtime. T3 Code also has Auto-accept edits and Auto, approvals
that last for a session, questions and forms, sign-in from the app, reasoning effort and Fusion tiers,
your own models, custom agents, steering, forks and rewind.

## Not verified

This driver was written from the SDK's published types, code and documentation. It hasn't been run
against a signed-in account. Check these first:

- Both levels, with an edit, a command and a read outside the folder.
- Full access on an account with company policy. The SDK's documentation ties
  `fetchManagedSettings` to an explicit token, while rein, like T3 Code, uses it with a saved login.
- Stop during a command, and resuming afterwards.

## Sources

- [`@microsoft/copilot-sdk` 2.0.16](https://www.npmjs.com/package/@microsoft/copilot-sdk/v/2.0.16)
- [Signing in to Copilot CLI](https://docs.github.com/en/copilot/how-tos/copilot-cli/set-up-copilot-cli/authenticate-copilot-cli)
- [Copilot CLI command reference](https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference)
- [T3 Code's Copilot provider](https://github.com/pingdotgg/t3code/tree/main/packages/provider-copilot)
