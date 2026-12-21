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
  have: completed, failed with OpenCode's error, or stopped. If the stream carried no reply text for
  that turn, the saved reply is shown. rein also lists each session's waiting permission requests
  (`/api/session/{id}/permission`). It shows the ones it never saw and removes cards OpenCode has
  dropped. Subagent sessions are caught up the same way.
- **An idle session with no end is caught up too.** If OpenCode reports the session idle after a
  turn started but the end never arrived, rein reads the end from history.
- **rein never guesses.** A turn ends only on an end found in history that is newer than the turn.
  Without one, the turn stays open, and Stop and force stop still work.

## When a turn ends

Only OpenCode's own `session.execution.succeeded`, `.failed` or `.interrupted` ends a turn. A failed
step (one model request, which OpenCode may retry) or a failed compaction does not, though its usage
counts and its error is used if the execution then fails without one of its own. A Stop that fails
the running step ends the turn as stopped, not failed.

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

## Sending

A prompt that never reached OpenCode (no connection), or that OpenCode refused (4xx), is reported as
not sent, so the daemon can put the message back. A prompt whose answer was lost after it was written
is reported as possibly delivered.

## Models

`opencode models` and `opencode debug config` are read through a temporary file, not a pipe. The
Bun-built CLI writes at most 64 KB to a pipe, which cut long model lists and hid the default
model ([models.md](models.md)).
