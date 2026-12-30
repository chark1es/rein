# OpenCode

How rein runs [OpenCode](https://opencode.ai) and keeps an OpenCode thread in step with it. The
adapter is `crates/rein-harness/src/opencode.rs` (ADR-005); the event stream is
`opencode/stream.rs` (ADR-198).

## One server per thread

Each OpenCode session is its own `opencode serve` on a random loopback port with a generated
password. rein needs OpenCode 2.2.6 or newer. A server that exits while it boots because another
OpenCode was holding their shared database ("database is locked", `SQLITE_BUSY`) is started
again on a fresh port, up to three times, a quarter of a second or so apart. That happens when
several threads wake at once. Any other startup failure is shown straight away. A server gets 30
seconds to answer before rein gives up.

When a thread uses rein’s MCP hub, the adapter tries one reconnect if OpenCode reports a
failed connection during setup. A definite failure still prevents startup. A server that is
still connecting can proceed. Before an idle session takes another prompt, rein checks for
a missing or failed hub and tries to add or reconnect it once when possible. If OpenCode
confirms a failure or still lists no hub after that attempt, rein says so once until recovery.
If the status is unreadable or the repair is still pending, the prompt proceeds silently.
A refused token needs attention. Repair waits while work is running because reconnecting
can interrupt tool calls. Stop during image preparation or the connection check
prevents the prompt from being sent. If the request is already in flight, rein
repeats the interrupt once OpenCode has had a chance to receive the prompt.

## The event stream

rein follows `GET /api/event`. A thread is handed over only once that stream has started, so the
first reply's events are not lost.

OpenCode keeps no copy of events it sent while nobody was listening, so a dropped stream could lose
a turn's end, a permission question or reply text. rein handles that like this:

- **Reconnecting is quiet.** A dropped stream is opened again on its own, with no error row. rein
  shows an error only when OpenCode refuses the stream (it won't fix itself) or five tries in a
  row fail, and then once per outage. A server that exits is reported as before.
- **Stuck streams are noticed.** The stream must answer within 10 seconds. An open stream with no
  event or heartbeat for 45 seconds counts as stuck (OpenCode sends a heartbeat every 10–15 s),
  and is reopened.
- **rein catches up each time the stream opens**, the first time too. It asks OpenCode which sessions are running
  (`/api/session/active`). If the thread's turn is no longer running, it reads the end from the
  session's history (`/api/session/{id}/message`) and finishes the turn the way the live event would
  have: completed, failed with OpenCode's error, or stopped. rein restores tool results and appends
  saved text only where the reply already shown matches the start of the saved blocks. If the
  stream returns midway through a block, rein waits for its full text before showing the rest.
  After several reconnects the full block must contain each connection’s words in order.
  When no complete copy arrives, rein keeps the fragments it received. A tool
  OpenCode explicitly aborted closes with the interruption reason in its output.
  rein also lists each session's waiting permission requests
  (`/api/session/{id}/permission`) and questions (`/api/session/{id}/form`). It shows the ones it
  never saw and removes cards OpenCode has dropped. Subagent sessions are caught up the same way.
- **An idle session with no end is caught up too.** If OpenCode reports the session idle after a
  turn started but the end never arrived, rein reads the end from history.
- **Late events stay with their turn.** rein checks the session sequence and execution or
  message IDs, so setting the clock back does not hide a reply. If an end is ambiguous, rein
  checks whether OpenCode is still running the session and looks up the saved result. After
  three failed status checks it reports the uncertainty instead of claiming success.
  While rein retrieves a missing reply after the execution ends, it declines new steers.
  If OpenCode finished the original execution and ran pending steers while disconnected,
  rein recovers the missing replies, tool results and receipts in execution order from
  the latest 50 history messages. If a failed run fills that page without identifying
  the steer, rein warns after three checks and leaves delivery unconfirmed.
  A Stop that overtakes a steer is repeated when OpenCode answers the write.
  Until OpenCode confirms cancellation, an unanswered steer stays marked **May have been
  delivered**. Resuming the queue never sends it a second time.

## When a turn ends

Only OpenCode's own `session.execution.succeeded`, `.failed` or `.interrupted` ends a turn. A failed
step (one model request, which OpenCode may retry) or a failed compaction does not, though its usage
counts and its error is used if the execution then fails without one of its own. A Stop that fails
the running step ends the turn as stopped, not failed.

A Stop pressed while a prompt is on its way is sent again once OpenCode has taken the prompt.

Stop, an approval answer and stopping a subagent each wait at most 10 seconds for OpenCode. A
server that takes the request and never answers no longer holds the session (its Stop, approvals
and sends) for two minutes; the action reports that it failed, and force stop still ends a turn
that will not stop.

An approval answer that OpenCode took but whose response never came back is not a failure. If
OpenCode confirms it on its event stream (`permission.replied`) while the reply is still out, the
answer counts. If not, the card is marked "may not have been sent" (ADR-210) and stays answerable,
and it closes when OpenCode confirms the answer later. A `permission.replied` for a request rein did
not answer (one answered in OpenCode itself) also closes the card. A reply that could not connect
was certainly not sent.

## Questions

OpenCode's `question` tool raises a form (`form.created`) and waits for the answer. rein shows it as
the question card Claude's questions use: suggestions as buttons, and your own words where the form
takes them (ADR-252). A subagent's question asks on the thread's card, naming the subagent.

- **Answering** sends the form's reply (`POST /api/session/{id}/form/{form}/reply`). An answer
  OpenCode would refuse (your own words where only a suggestion counts, a required question left
  empty) is not sent; the error names the question.
- **Denying** cancels the form with a message (`DELETE /api/session/{id}/form/{form}?message=…`), so
  the agent carries on without an answer. A cancel without a message ends the step that asked.
- **A form rein cannot show** (a link to open, a number or yes/no value, a hidden field, a question
  that depends on another) is cancelled with the reason, and a notice in the thread says so once
  OpenCode took the cancel. When it does not, the thread says that OpenCode waits, and rein keeps trying.
  Stopping the turn ends the question as well.
- A question from an MCP server belongs to no session (`global`); it shows on the thread's card. One
  raised while the event stream was down is not caught up.

## Permissions

What your `opencode.json` denies is refused in every mode (ADR-252). The mode decides the rest:

| Mode | What your config does not deny |
| --- | --- |
| Approval required | commands, edits and folders outside the project ask |
| Auto-accept edits | edits are allowed; commands and folders outside the project ask |
| Full access | everything is allowed, also what your config asks for |

In the asking modes every other action follows your OpenCode config.

OpenCode reads a session's rules after the agent's, and the last rule that matches decides. So rein
gives the session the agent's own rules again, in their order, with the mode's answers in them:
`{"*": "deny", "git *": "allow"}` for commands still allows only git, and in the asking modes git
asks.

- The rules are read from `GET /api/agent` when a session opens and on a mode change, and again when
  OpenCode reports that its agents changed (`agent.updated`), so an edit of `opencode.json` counts
  in a running thread. They are also read again when the event stream reconnects, since that report
  may have been missed. When a changed list cannot be read for 10 seconds, the thread falls back to
  asking, as below, instead of keeping rules that might undo a new deny. A starting server lists its
  agents before your config is in them; rein waits up to 10 seconds until `GET /api/plugin` shows that it is.
- If the rules cannot be read, a notice says so and nothing is allowed on their account: Full access
  follows your OpenCode config, asking where it asks, and the other modes ask for every command, edit
  and folder outside the project.
- A subagent gets its own agent's rules in the thread's mode as soon as OpenCode announces it, so
  what you deny one agent holds there. Until then, a moment before its first step, it has a copy of the
  thread's. A failure is a notice.
- Changing the mode reaches the thread's subagents too, and keeps what OpenCode itself added to a
  subagent's session. If a running subagent could not be given a stricter mode, the change reports
  it.

## Retries and limits

While OpenCode retries a refused request by itself, the turn shows the retry and goes on. It
becomes a usage limit only when the turn fails on it ([metering.md](metering.md#limits-and-resets)).

Repeated retry notices without output share one stall window plus the longest advertised wait.
Output starts a fresh window. The usual holds still apply and `REIN_TURN_STALL_MINUTES=0`
turns the watchdog off.

## Sending

Before sending or steering, rein checks images one at a time off the async worker. An unreadable
image or one outside the decoder’s limits is named by path with a note. The rest of the message
can still reach the model. No prompt is replayed to work around an image error.

A prompt that never reached OpenCode (no connection), or that OpenCode refused (4xx), is reported as
not sent, so the daemon can put the message back. A prompt whose answer was lost after it was written
is reported as possibly delivered.

## Models

`opencode models` and `opencode debug config` are read through a temporary file, not a pipe. The
Bun-built CLI writes at most 64 KB to a pipe, which cut long model lists and hid the default
model ([models.md](models.md)).
