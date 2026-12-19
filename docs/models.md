# Harness models

rein never names a model. Every model a picker offers comes from the harness itself (or, for a
harness routed through CLIProxyAPI, from that profile's catalogue), and a new thread starts on the
model the harness reports as its default. No picker offers a "Default" placeholder row or level
(ADR-081).

## Choosing a model

Open the model control in a new thread or a reply. Click or tap a model, or use the arrow keys
and press Enter. The check moves to your choice and the picker stays open with your search intact.
You can adjust the reasoning level and speed the model offers, or choose another model.
If you choose several models quickly, the check stays on your last choice while the computer
catches up. In a reply, changes to reasoning and speed show up immediately. rein sends them
once the computer accepts the model. If you pick another model first, rein discards the waiting
changes. If the computer refuses the model, the check returns to the last model it accepted.
After tapping a model, you can type on a connected keyboard to keep searching.
Choosing a model on another harness in a reply still asks you to
[confirm the switch](provider-switch.md).

Press Escape, click outside or click the model control again to close the picker. On a phone
you can also tap **Done** or swipe the composer’s sheet down. Closing the picker keeps your choice.

## Detection

The daemon asks each installed harness CLI for its models, all at once, every time it starts
serving. A configured ACP agent is probed at startup only when it has no stored models yet (see
below):

| Harness | How it lists models | Which model is marked `is_default` |
|---|---|---|
| Claude Code | `claude -p --input-format stream-json …` and an SDK `initialize` control request | `ANTHROPIC_MODEL`, else the user settings' `model`, else the model its `default` alias resolves to (Claude Code's built-in pick) |
| Codex | `codex app-server`, `model/list` (paged) | the `model` from `config/read`, else `isDefault` |
| OpenCode | `opencode models` | the `model` from `opencode debug config` |
| Antigravity | `agy acp`, `initialize` + `session/new` (the session is closed after) | `currentModelId` |
| ACP agent | the configured command, `initialize` + `session/new` | the probe session's `currentModelId` |

OpenCode's two commands write to a temporary file instead of a pipe. The Bun-built CLI writes only
one 64 KB pipe buffer, which cut long model lists and hid the default model.

Each probe is a short-lived child in its own process group with a hard deadline (20 s; 45 s for
an ACP session). It is killed when it finishes, fails, times out or is dropped; on Windows it runs
without a console window and its tree is ended with a detached `taskkill`. A failure carries a line
or two of the CLI's stderr with anything credential-shaped redacted.

Claude Code runs with `--safe-mode --no-session-persistence`, so no hook, plugin or MCP server of
the person's runs and the throwaway session stays out of `claude --resume`. An older CLI that names
one of those flags in an "unknown option" error is retried without that flag only; any other early
exit is reported, never retried. Codex's `config/read` has its own 3 s limit; if it is slow or
fails, `model/list`'s own `isDefault` mark stands. A configured model the list does not name is
added to it, so the mark always points at a row; when the CLI names nothing, no row is marked and
the picker starts on the first.

Where the CLI says which reasoning efforts a model takes (Claude Code's `supportedEffortLevels`,
Codex's `supportedReasoningEfforts`), the model carries them and the effort control follows the
chosen model. A model the CLI says nothing about keeps the harness's own control. The daemon
accepts a level when either the harness's own list or the cached model (for a blank or `default`
model from an older client, the marked one) names it. A model also carries `default_effort`, the
level it runs at when none is named, when the CLI says (Codex's `defaultReasoningEffort`, a
configured agent's opening thought level); the picker starts on it.

## Starting on the harness's default

The new-thread draft (opened from the project chooser, a project's own New thread, or the inbox's
start screen, `InboxStart`), a harness switch, a scheduled task and a delegated subagent on another
harness start on the marked model (else the first listed) and on that model's `default_effort`,
and follow the list until the person picks or types a model. Until they do, the form sends the
`default` placeholder (no model) and no level, so the harness resolves its own configuration at
start, including what a probe cannot see (a model set only in a project's Claude Code settings,
or a workspace OpenCode config). That holds for every harness list, marked or not; only a proxy
catalogue sends the model shown. Nothing downstream fills an untouched value in: the Codex
adapter names no turn `effort` until the thread carries a level rein named, and clearing one
restores the workspace's configured `model_reasoning_effort`. An edited scheduled task keeps its
stored model while the field is untouched.

A Claude Code thread takes a new effort on its running process (`apply_flag_settings`), so its
background agents and commands keep running, once the process reports the new effort applied;
clearing the effort, or a CLI that does not take it in place, waits for the next session (ADR-228, see [mcp.md](mcp.md#the-session-lives-as-long-as-its-work-adr-228)).

The thread row keeps the selection (`model`, `reasoning_effort`) apart from what a session
reports running (`reported_model`, shown by the picker and used for pricing). Only the selection
is ever sent to a harness, on start, resume and reconciliation; `effort_named` tells a resumed
session whether rein ever named a level on that conversation (ADR-081). Codex's configured `model_reasoning_effort`
is each model's `default_effort` when the model takes it. A configured agent that names no models
is chosen as it is ("Agent picks the model") and sends no model. With nothing detected the field
stays empty and Start is disabled. The daemon refuses a blank model.

Threads made before this (or by an older client) may still carry `default`. Every adapter passes
no model flag, variable or ACP `session/set_model` for it, so the harness runs on its own
configuration; the thread's picker shows it on the marked model. A proxy catalogue marks no model
(a proxy has no harness configuration), so a routed harness's picker starts on its first model. A
thread left on `default` when its harness's toggle is turned on would reach the proxy with no
model, so its next session refuses to start with "This harness now routes through <profile>;
choose one of its models" (shown translated in the thread) until a model from the profile is
picked. A cached list an older daemon wrote (one with a `default` entry) is dropped on load and detected again, since its default lived on that entry.

## If a Codex session stops responding

When a thread opens, rein waits up to 10 seconds for Codex to list the model's settings. A slow
list leaves those settings unknown and the thread can still run. Codex also gets up to 10 seconds
to start optional MCP servers. A server that fails to start gets one warning in the daemon log
per session. The turn can continue with the available tools.

If the app-server exits, rein ends the stream and reports the exit with a short, redacted
summary of any diagnostics. If Codex takes more than two minutes to initialize, open the
thread or accept a turn, rein retires that process. Your next message starts a fresh process.
Check what ran before resending a message that Codex might have accepted.

If a proxy or gateway rejects a Codex request with a 401, check the credentials for that route.
When Codex reports an expired login on a direct connection, run `codex login` on the
computer running the thread.
Set `CODEX_HOME` to the directory in the error so you sign back in to the same account setup.

## Cache and refresh

The lists are kept in `harness-models.json` in the daemon's data directory and answered from
memory, so a picker never waits on a CLI. `ListHarnessModels { refresh: false }` returns every
list at once; a harness that has never been read is returned as `detecting` and its list arrives as
a `HarnessModelsEvent`. `refresh: true` re-detects in the background (one harness, or all), with
one detection per harness however often it is asked. A failed detection keeps the last list and
records the error; an uninstalled harness is reported as `unavailable` and dropped from the file.

Each configured ACP agent has its own list (`agent_id`), from the models its last successful probe
advertised. An agent is a third-party command (and an ACP session is slow), so the daemon starts one
only when:

- the daemon starts and the agent has no stored models (one that does keeps its list);
- the agent is added or edited;
- a device that may probe agents (Admin scope, or a local client) reads a list the agent has never
  answered, or refreshes it.

Any other device only reads the stored list; its reads and refreshes never start an agent. An agent
whose command is missing is recorded as `unavailable` without starting anything. A refresh from one
agent's picker sends `agent_id` and re-probes only that agent.

A device that may not probe agents is also held to one refresh per list every 5 s; a refresh inside
that window answers with the current lists without detecting again.

Every catalogue carries a `revision` that rises on every change, so a client keeps the newer of a
reply and an event. The app reads every list as soon as its connection comes online and after
every reconnect, and re-reads once if a list is still detecting after the slowest deadline.

rein 1.2.0 clients sent `ListHarnessModels { host, harness }` and read a flat `models` list. That
form still parses and the reply still carries `models` for the one requested harness, answered
from the cache instead of a fresh probe; a harness this daemon does not run now lists nothing
instead of failing.
