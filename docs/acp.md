# Local ACP agents

rein can run any command that speaks the [Agent Client Protocol](https://agentclientprotocol.com)
over stdio, alongside the four built-in harnesses. You configure the command; rein launches it
directly, drives the protocol, and shows the same thread, tool, approval, usage and resume surfaces
as a built-in harness.

You install a command you configure here, keep it current and manage its credentials. Settings says
**Managed outside rein** for exactly that reason. rein can also install an agent from the public ACP
registry after you confirm it, and it knows how to run Copilot, Cursor, Kiro, Pi, Muse and fx by
name: see [provider-catalog.md](provider-catalog.md). Pi is configured here too, but rein speaks its
own RPC mode instead of ACP, so [its section](provider-catalog.md#pi) applies and not this page's
protocol details.

## Add an agent

1. Open **Settings → Harnesses → Local coding agents**.
2. Choose **Add ACP agent** and fill in:
   - **Display name** — what the picker and Settings show.
   - **Instance id** — a lowercase slug, unique on this host (`deepseek`, `my-agent`).
   - **Command** — an executable name resolved on `PATH`, an absolute path, or a path from your home folder (`~/bin/agent`).
   - **Arguments** — one literal argument per row.
   - **Environment** — optional extra variables, one row per `NAME=value`.
   - **Working directory** — the thread workspace (default), or one fixed absolute path.
3. Save, then choose **Check**. rein starts the command once, performs the ACP `initialize`
   handshake and opens a session, then stops it. The row shows the version the agent reported and
   whether its executable was found.

A configured agent appears in the **New thread** harness picker next to the built-ins. Selecting it
reads the models the agent advertises; leave the model as `default` to let the agent choose, or type
an id it advertises.

### Example

For an executable called `dsh` that takes `--profile acp`:

| Field | Value |
|---|---|
| Display name | DeepSeek Harness |
| Instance id | `deepseek` |
| Command | `dsh` |
| Arguments | `--profile`, `acp` |
| Environment | (empty) |
| Working directory | Thread workspace |

## How rein runs it

- **Directly, without a shell.** The executable and each argument are passed as an argv array. A
  shell never parses them, so quotes, globs, `$VARS`, pipes and `&&` are literal characters, not
  syntax. A path with spaces works; a command that needs shell parsing does not.
- **From an absolute path.** The command is resolved once, before the child starts: an absolute
  configured path that is an executable file, or a name found through an absolute `PATH` entry.
  A path starting with `~/` (or `~\` on Windows) is read from your home folder, as you would
  type it in a shell; nothing else is expanded.
  Relative `PATH` entries are ignored, because the child starts in the thread workspace. On Windows
  `.bat` and `.cmd` files are refused: they only run through `cmd.exe`, and rein never uses one.
- **In its own process group.** Interrupt and shutdown reach the tools the agent started, exactly as
  they do for a built-in harness.
- **With your privileges.** The command runs as the same user as the rein daemon. Environment
  overrides apply to that child only; secrets you put there are visible to the agent process.
- **In the chosen working directory.** The thread workspace by default, or the fixed path you set.
- **With the rein MCP hub** when the thread provides one, over HTTP if the agent advertises
  `mcpCapabilities.http`, otherwise over the stdio bridge.

## What the adapter supports

The generic adapter is the shared ACP runtime used by Antigravity, so an agent that implements the
protocol gets:

- one session per thread, with prompts and streamed assistant text;
- tool calls and their output: an update that names only a status keeps the output and counts shown
  so far, and a raw result is shown only when the agent sent no text;
- plans and thought chunks (thoughts stay out of the transcript);
- `session/request_permission` approvals, answered by the thread's approval card. The card shows the
  agent's own options; plain Approve and Deny (the shortcuts and a notification's buttons too) pick
  the one-time option, and a lasting one only when the agent offers nothing else;
- file reads and writes for the agent, inside the thread's folder only: a link that leads out of it,
  a dangling one included, is refused;
- cancel, which asks the agent to stop the current turn without killing the process. Any
  permission request still open is answered `cancelled` first, as the ACP spec asks, so an agent
  waiting on that answer can reach its cancel point, and its card closes when you press Stop. A
  request the agent sends while it stops is answered `cancelled` too and never shown. Closing the
  session does the same, and waits briefly (2 seconds at most) for those answers to be written
  before it closes the agent's input. An Approve that races the Stop runs nothing. A Stop while the
  prompt's images are still being prepared keeps the prompt from being sent at all;
- `session/load` resume when the agent advertises `loadSession`/`sessionCapabilities.load`, and
  `session/resume` when it advertises only `sessionCapabilities.resume` (resume reattaches without
  replaying history); when it advertises neither, a restart starts a fresh session and replaces the
  stored id rather than failing the thread. A sign-in request or typed quota refusal keeps
  the conversation. Rein's SDK bridge also keeps it on a temporary failure, such as a
  conversation open in another program. For other JSON-RPC error replies, rein continues the
  message on a fresh session with the thread's history and says so
  ([provider-switch.md](provider-switch.md#when-the-saved-conversation-is-gone));
- the models and modes the agent advertises, whether in `session/new`'s legacy `models`/`modes`
  objects or in the ACP v1 `configOptions`. A generic agent that advertises both uses
  `configOptions` and selects with `session/set_config_option`; the legacy catalogue is used only
  when no v1 model or mode option is offered.

Antigravity keeps its exact catalogue of models, its case-sensitive default aliases and its own
wording ("Antigravity stopped the turn: …", "Antigravity is requesting permission", "the account
offers: …").

Editing an agent's command line or working directory clears the session ids of threads that used the
old configuration, so a later resume never replays a conversation the new command never saw. The id
is cleared in the stored thread too, not just for the attempt: a start that fails before the agent
opens a session cannot leave the old id behind to be replayed by the next try.

Model choices are read from the last successful `Check` result, which is stored in the list, so a
`view`-scoped device can offer them without starting a process. The probe reads the same catalogue a
start selects from: when an agent publishes both the legacy `models`/`modes` objects and ACP v1
`configOptions`, the picker offers the `configOptions` ids. It leaves the model as `default` until
you choose one. A probe is admin-only; when one is refused, the picker shows the error and lets you
type a model id instead of retrying the probe. A failed `Check` (a refused request, or an answer that
carries the agent's own error) falls back to the previous models; a probe whose configuration was
edited while it ran stores nothing and reports a conflict, because its answer describes the command
that no longer exists. That conflict is the same whether the superseded probe succeeded or failed.
One probe runs per agent at a time: the Check control stays busy until the original probe settles, so
an edit cannot start a second handshake. A probe never holds the connection: other requests on the
same socket keep answering while an agent finishes its handshake.

During `session/load`, each update from the requested session starts a fresh
two-minute wait. Updates from other sessions do not extend it. The whole
replay has a 30-minute limit.

A `session/resume` or `session/load` reply may name the session without repeating its catalogue. The
agent already knows the thread's model and mode from the session it is continuing, so rein keeps the
saved model and sends the prompt rather than rejecting it against an empty list. The mode is the
exception: a resumed reply with no mode catalogue cannot prove which native permission level the
agent restored, and it may be wider than the turn's ceiling (for example a supervised outside
agent's). rein therefore refuses such a resumed session unless the turn asked for full access, which
no native mode can exceed. The refusal does not fail the turn: the stored session id is dropped and
the same turn starts a fresh session with the usual bounded handoff, and that session applies and
checks the requested mode itself, so the grant still fails closed. When the resumed session
reports the model it actually restored, the thread keeps that model: the summary, the stored thread
and the next session all name it, instead of the `default` alias or an id the agent is no longer
running. Typing `default` afterwards returns the thread to the agent's own choice. A load also
replays the old conversation as session updates; rein consumes that history before the new turn, so
it is neither shown twice nor able to fill the event queue and stall a long conversation. A slow
consumer cannot grow the reader's memory either: every session update and unknown notification the
reader holds for it is counted against one bound of four session queues, and beyond that the newest
is dropped and counted. A line on the agent's stdout that is not a protocol frame (a stray log line,
JSON with neither a method nor an id) is skipped, not queued: rein logs one warning per kind of line,
without its text, and never fails the turn over it. Only an unbroken run of 64 such lines raises one
failure row, because an agent whose output is that broken cannot be followed. A permission request has its own small bound, and one that
arrives when that bound is full is answered at once with the cancelled outcome instead of being
dropped, so every request id the agent sent gets exactly one reply and none is left waiting. The
terminal reports (a transport close, stdout closing and the process exit report) take a separate
queue that is never counted or dropped, so a permission backlog can never delay an exit. Under
pressure a reserved event gets the next slot, so a flood of text never hides the event that decides
what a request means or that the agent is gone. While the consumer keeps up the lanes are merged by
arrival order, so a permission request that arrived before an update is not overtaken and a close
never arrives before the words read ahead of it. A turn's settlement also keeps its place behind the
updates already read.

A resumed session can still report the exact selected model as current after it disappears from
the picker. That id is accepted for this resume only. The latest advertised slash commands are
retained during load and between prompts. Attachment links use escaped file URIs.

When an agent announces a wider or unknown mode, rein tries to restore the chosen level and
stops an active turn if that fails. This includes changes reported in a model or reasoning
effort reply. Antigravity can report its mode through either ACP interface even when rein
uses its legacy catalogue to change it. Equivalent spellings of a level count as confirmation.
If an option write returns the old value, rein waits up to 250 ms for a newer confirmation.

Approval to change mode applies only to later frames of the same prompt and session.
A generic approval can leave Plan. Full access requires an explicit choice unless it is
the only supported exit from Plan, as on Cursor CLI. With Copilot and Kiro, a change of
persona grants no change to the separate permission option. A stop for an unexpected
permission change cannot schedule a quota resume.

If an agent initially lists no modes, rein can use a list that arrives later. Without a
way to restore the chosen level, a new wider or unknown mode stops the turn. A known
wider starting mode is refused. An unfamiliar initial name with no catalogue is still
accepted for Approval required on a generic agent. For fx a change requires a new
process. All these checks depend on the agent reporting changes and cannot undo an
action it took before reporting one.

A typed quota refusal (`-32003`) keeps the conversation and enters the existing limit policy.
Only a future reset timestamp with a time zone can schedule a resume. A short text reason can
appear alongside an RPC failure. Structured payloads are excluded. When Copilot reports one
of its known lost-session errors, a later prompt uses a new process.

The new-thread and composer mode pickers only offer a choice rein can map onto an advertised mode id.
The mapping is the daemon's: Approval required → `default`, `ask`, `manual` or `supervised`;
Auto-accept edits → `accept-edits`, `acceptEdits` or `accept_edits`; Plan → `plan`, `read-only` or
`readonly`; Full access → `auto`, `full-access`, `full_access`, `bypass` or `bypassPermissions`. Plan is offered at creation
and mid-thread wherever the agent advertises it.

While rein checks for a missing mode, the permission control and **Start** stay disabled.
If the agent lists no modes, a new thread can use **Approval required**, which asks for no
mode change. If the agent lists modes but rein recognizes none of them, the daemon would
reject every choice. **Start** stays disabled and the composer suggests another harness.

If the check fails, rein uses the last successful list. Without a saved list the composer
says it couldn’t check the modes and lets you request **Approval required**. The daemon
checks the request against the actual session when it starts.

Choosing the `default` model on a live agent is deferred rather than refused: ACP has no "reset to
the agent's default" method and the catalogue does not say which entry is the default, so the change
applies from the next session instead of pretending the running one switched. The summary shows
`default`, and the next turn starts a session on the agent's own choice. Once that session starts it
reports the model it restored, and the thread keeps that model (above), so `default` is a way back to
the agent's choice rather than a label that stays on the thread.

When an agent has a fixed working directory, **New thread** shows that directory before Start and
the thread's workspace (Files and Changes) is that directory, not the thread workspace a built-in
harness would use.

A plan an agent publishes is shown in the turn as a quiet checklist: each step with a mark for
pending, in progress or done. The newest plan replaces the previous one for that turn.

What rein cannot normalize stays the agent's own business: its sign-in flow, sandbox, model names,
configuration files and any vendor-specific extensions. All ACP agents can report a quota
refusal with code `-32003`. Antigravity also recognises limits from its own wording and
keeps its own fallback transport and login behaviour.

### Antigravity failures

- **A failed start says why.** When `agy acp` cannot start a session (signed out, out of quota,
  `initialize` timing out, a crash), the thread shows that error in agy's own words. A stored
  conversation agy refuses to load is the exception: the message continues on a fresh session with
  the thread's history (ADR-200). rein no longer swaps in the older stream-json transport, which failed
  the same way one launch later and ran an approval thread in plan mode meanwhile.
- **The fallback is only for an agy without ACP.** rein uses stream-json only when agy rejects the
  `acp` subcommand or its flags with a usage error, or answers `initialize` with "method not found".
  That session then starts with a notice in the thread naming what is missing (approval requests,
  in-place model and mode changes, and edits on an approval thread, which runs in plan mode) and
  what agy printed. It asks you to update an agy older than 1.5; on a newer one it says rein's launch
  flags were rejected, since updating would not help. `REIN_AGY_TRANSPORT=acp` turns the fallback off; `stream-json` forces it.
- **A turn that ends without a reply is a retryable failure.** agy ends a turn that died mid-way (a
  network drop, a 502, a quota error) with a plain `end_turn`. When a prompt gets no reply text, no
  tool call, no plan, no approval request and no usage limit, the turn fails with "Antigravity ended the turn without
  a reply" and can be retried, instead of showing as completed with nothing in it. A slash command
  (a prompt starting with `/`) may finish silently and still completes. A generic ACP agent's empty
  turn completes as before.
- **rein reads agy's own record of each turn to find out how it really ended** (ADR-213). agy keeps
  one SQLite log per session, `<profile>/conversations/<sessionId>.db`, where the profile is
  `~/.gemini/antigravity-cli` unless `REIN_AGY_GEMINI_DIR` or `REIN_AGY_APP_DATA_DIR` moves it.
  Before each prompt rein notes the log's last step; when agy ends the turn, rein reads the steps
  that prompt added (read-only, within a second) and the last reply or error step decides:
  - a quota or rate-limit error is a usage limit with the reset time agy recorded, so the thread
    resumes on its own;
  - a network drop, a timeout or a 5xx is a retryable failure, and so is a 404 once the model had
    started answering (before that it is an unknown model and is not retried);
  - a saved thinking block the model rejects retires the agent's conversation, so the next message
    starts a fresh session with the thread's history (ADR-200);
  - a Google account that needs verifying asks you to run agy on that computer to verify it;
  - any other error step fails the turn with a retryable "Antigravity stopped this turn because of
    an error";
  - a finished reply step that asks for no more tools means the model answered, so a turn whose
    reply never reached the stream completes instead of failing as empty.

  agy reports a quota hit it recognised itself as the stop reason `refusal`. rein treats that as a
  usage limit too: with the reset time when the log has the quota error, otherwise as a limit with
  no reset time (a logged failure wins).

  If the log is missing, locked, a link, or not in a shape rein knows, the turn is reported exactly
  as agy said, and the empty-reply rule above still applies.
- **rein's MCP hub accepts agy's `notifications/roots/list_changed`** (and any other notification)
  with `202 Accepted`, so agy keeps its connection to the hub.

## Protocol surface

Writes need the `admin` pairing scope; listing is available to `view`.

| Request | Answer |
|---|---|
| `ListAcpAgents` | Configured agents with installed state, executable path, last reported version and the models/modes from the last successful probe. Environment values are masked and the literal argument list is omitted. |
| `GetAcpAgent` | One configuration with its real argument list and environment values, for the edit form. Admin only. |
| `AddAcpAgent` | Stores one configuration; the id must be unique. |
| `UpdateAcpAgent` | Replaces one configuration. The id cannot change; any edit clears the old version, models and modes. |
| `RemoveAcpAgent` | Removes the configuration. Threads and their history are kept. |
| `ProbeAcpAgent` | Runs the ACP handshake and one session, and reports version, models and modes. Admin only. |

The list lives in `acp-agents.json` in the daemon's data directory. Entries are validated on load as
well as on save: a hand-edited entry the form would reject (a NUL in an argument, an empty command)
is dropped with one log line instead of failing a thread at spawn time. When two entries claim the
same instance id, the first is kept and the later one is dropped with a warning, so a configuration
never has two answers to "which command is this agent".

## Security

An agent does not start in [a fork's code](worktrees.md#code-from-a-fork) until you choose **Run setup…**: rein
cannot know what it would read or run there. One with a fixed working directory elsewhere does.

A local ACP agent is third-party code. Adding one is equivalent to running that executable in a
terminal as the daemon user:

- review the agent's source and license before adding it;
- prefer an absolute path or a binary you installed and control;
- environment overrides and the agent's own credential store are the only secret paths — rein never
  puts a secret in argv. An environment value can be a 1Password reference (`op://vault/item/field`),
  read when the agent starts or is checked and never stored ([secrets.md](secrets.md));
- `ListAcpAgents` masks environment values and omits the argument list; only an admin-scoped
  `GetAcpAgent` returns them for the edit form, and `acp-agents.json` is readable by the daemon user
  alone;
- removing an agent from Settings does not uninstall it, revoke its credentials or erase its files.

rein validates the form (id shape, non-empty name and command, environment names, absolute fixed
working directory) and the executable's existence, but cannot verify that a command is trustworthy
or that it implements ACP correctly. A command that is not an ACP agent fails its `Check` with the
daemon's ACP error.

The form accepts either platform's absolute path form (`/dir`, `C:\dir`, or a UNC share) because the
daemon that validates it may run on a different platform than the browser or phone you configured
it from; the daemon has the final say. The same holds for a command from the home folder: the form
accepts `~/…` and `~\…`, and a daemon on Linux or macOS refuses `~\…`, where a backslash is part of
a file name. The display-name cap counts characters, not bytes, on both
sides.
