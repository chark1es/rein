# Switching a thread to another harness

A thread can change provider between turns. The history, workspace and every
setting the new harness offers stay with it; the next turn starts a fresh
session there and continues from a bounded handoff of the conversation.

## Where it is offered

- **The composer's model picker.** As in T3 Code, the rail lists every built-in
  harness and configured ACP agent. Picking a model under another one asks
  first (**Switch to Codex?**, saying the next turn starts a new session from a
  handoff), then switches the thread with that model. A harness that is not
  installed is shown dimmed with the reason; while a turn runs or messages are
  queued every other provider is dimmed with "Switch providers once the turn
  ends and nothing is queued." A refusal from the daemon is shown as a toast.
- **The thread header.** The harness name beside the title is a control. It
  opens one compact list, like the composer's model control: each other harness
  installed on that host and each configured ACP agent is a group of its models,
  under one search. Pick a model and the thread switches to it. There is no
  `Default` row: the harness's own default model is listed like any other. To use a
  model a harness does not list, type its id into the search and pick
  **Use "…"** under that harness. A harness that has listed no models yet is
  named under the list. The list stays open after a switch, with the chosen model checked.
  Choosing a different model under that same harness changes the model without another handoff.
  If you pick again during a switch, rein waits for the switch to finish and applies only
  your latest choice. A refused switch keeps the list open with the reason.
- **The command palette.** `⌘K`, then **Switch harness…** for the thread in view.
  On a phone, and from the palette, the same list opens in a sheet.

Only installed harnesses are offered. An adapter the daemon cannot start would
only fail after the switch, so it is not listed.

## What happens

1. The old harness session is shut down cleanly. No next session can start
   until it has ended, so the thread never has two live sessions.
2. The old harness-native resume id is cleared on the stored thread, so a
   daemon restart cannot resume the old conversation.
3. `HarnessSwitched { from, to, at }` is journaled and the transcript shows a
   quiet divider: **Switched from Claude Code to Codex**.
4. The first turn on the new harness starts a fresh session and sends a bounded
   handoff of the thread's journaled messages before your request, whether that
   turn began as a Send, a message promoted from the queue, or an auto-resume.
   The builder and budget are the same ones the import fallback uses
   ([docs/import.md](import.md)): 16,000 UTF-8 bytes by default,
   `REIN_HANDOFF_BYTES` clamped to 1,024–64,000. Your request is appended
   verbatim and is never shortened. The flag is cleared only once the harness
   accepts that prompt, so a failed start or write still sends the history on
   the retry. That clear also names the switch it belongs to and changes only
   the flag, so a write that finishes after the thread has switched again can
   never restore the old harness, model or resume id. Later messages resume the
   new session normally. A message still waiting behind the running turn is not
   history: the handoff leaves every queued prompt out, by its recorded id, and
   those ids are kept durably until a provider accepts the prompt, so a restart
   does not turn a queued message into history. That covers a message the daemon
   promoted from the queue itself: if the provider never takes it, it stays
   undelivered and out of the handoff, and a resend is carried once. A
   rate-limited write parks the request you sent, not the prompt with its
   handoff block; the block is built again for the next delivery instead of
   being wrapped twice. A turn is only shown as done once that acceptance is
   durable (and the switch flag is cleared), so the thread cannot look idle
   while the journal still calls your request undelivered. That holds even when
   the harness reports the turn and then exits: a prompt it accepted is not
   settled before the journal has the acceptance, so a switch in that window
   carries both the request and the reply. While that write is open, the output
   the adapter reports is held rather than published, and consecutive text is
   merged in the hold the same way live output is, so a long reply cannot
   overflow the hold and lose its tail. If the adapter's stream ends inside
   that window, the daemon applies the held reply before the end is settled as
   a failed stream end, so the words are not lost. A journal that refuses the
   acceptance, or the handoff clear that belongs to it, is retried; the turn is
   not marked durable until both land, so the prompt is never left recorded as
   undelivered beside a turn that already ran.
5. Each turn is metered against the harness and model that actually ran it.
6. A recorded usage limit belonged to the old provider, so the switch clears
   it and its countdown leaves the sidebar and the phone inbox. An armed
   auto-resume still refuses the switch, because it owns a prompt.

Switching back to a harness the thread used before starts a fresh conversation there too: step 2
cleared that harness's resume id, so rein never resumes a conversation another harness has moved
past (DL-45; a regression test covers A→B→A). The fresh session is a rein compaction: it is recorded
in the timeline (trigger *harness switch*), and with Settings → Labs → Compaction checkpoints on it
carries the checkpoint ahead of the history ([compaction.md](compaction.md)).

The thread's sidebar row keeps the providers it used before as a small stack behind its harness
logo ([thread-extras.md](thread-extras.md#thread-rows)). Moving a thread to another project uses the
same fresh-session handoff ([thread-extras.md](thread-extras.md#move-to-project)).

## What the next session receives

A portable handoff uses the same history after a switch, an import that cannot
resume, a fork that cannot copy the session, a rewind, a full context window, or
a saved conversation the harness no longer has.
Short conversations fit intact. In a long one, rein gives priority to the most
recent question and reply, the original request, and recent tool outcomes.
It keeps the selected entries in order, including partial replies from interrupted
turns. A command can include its status and a short tail of its output. Reasoning,
raw tool state and earlier attachments stay out. Your new message goes through
in full with its attachments.

The handoff lists every range it left out. An agent with
[rein tools](outside-agents.md) enabled can use `rein__thread_read` to look up
saved entries in this thread. The numbers count from one, including the
request being retried if the first session accepted it. If a constraint is critical, repeat it in the
new message. Codex receives the history as individual messages when supported.
Other harnesses and older Codex versions get a block of text with the authors
identified. If Codex might have received the history but failed to start the
turn, the next attempt uses a fresh session to avoid sending it twice.

## When the saved conversation is gone

Each harness keeps its own copy of a conversation, and rein resumes it when a thread's session has
to start again (after a restart, or after an idle session was closed). That copy can disappear:
Claude Code cleans up old transcripts or runs with another `CLAUDE_CONFIG_DIR`, Codex's rollout
file was deleted or `CODEX_HOME` changed, agy was updated or its profile reset, or an OpenCode
session was deleted. When the harness says so, rein starts a fresh session for the same message
with the thread's history in front of it, once, and adds a quiet line to the thread saying it
continued in a new session. The next messages use that new session normally.

rein only does this on the harness's own word, never on a timeout or a crash:

- Claude Code: "No conversation found with session ID", on its error output before it said
  anything else or in its failed result. A transcript that exists but holds no message (the CLI was
  stopped before it saved the first prompt) is caught before Claude starts at all; a transcript
  rein cannot read is left to Claude.
- Codex: "no rollout found for thread id". A thread archived with `codex archive` is unarchived and
  resumed instead, with its history intact.
- Antigravity and other ACP agents use a fresh conversation after an error reply to load or
  resume. A sign-in request or typed quota refusal keeps the saved conversation. The built-in
  SDK bridge also keeps it until the provider reports that the conversation is gone.
- OpenCode: a 404 for the stored session.

Codex can also keep a thread whose saved history it no longer accepts (`invalid_encrypted_content`
on every turn). That turn fails with a short explanation, and the next message starts a fresh
session with the history.

## When the context is full

If the harness rejects your request because the conversation filled its context
window, rein starts a fresh session and tries that turn again once. A quiet line
in the thread marks the change. You do not need to run `/compact`. A second
refusal is shown as an error. If the request and attachments alone are too large,
shorten the message, remove attachments or choose a model with a larger window.

Terminals and delegated threads keep running. If replacing the session would
stop work the harness still owns, rein leaves it running. Wait for that work to
finish or stop it before trying again. If a request is waiting for approval,
answer or dismiss it first.

rein uses the model's reported window when available and otherwise assumes
128,000 tokens. It budgets one token per UTF-8 byte of text, 8,192 per image and
4,096 per other attachment. For instructions, tools and work, it reserves the
larger of 16,000 tokens and a quarter of the window, up to half of a small
window. During recovery the history gets up to `REIN_HANDOFF_BYTES`
(default 16,000 bytes) from the room left after the request and reserve.
If nothing fits, rein uses a short note from the reserve to point to the
saved entries.

## Settings that carry over

The permission mode, reasoning effort and fast tier follow the thread when the
new harness offers them. A setting it does not offer is dropped to that
harness's safe default, and the switch reports which ones and the values they
held:

- a **Plan** mode moving to a harness without one becomes **Approval required**;
- a reasoning effort the new harness does not expose returns to its default;
- a fast tier moving to a harness without one is turned off.

A configured ACP agent names its own modes and efforts at session start. The
switch resolves that catalogue before it commits (the same check Settings runs),
so a value the agent does not advertise is dropped to its safe default and
reported instead of being carried into a session that cannot start. When the
agent names its modes but none is a safe replacement — for example it offers
only `accept-edits` and the thread is in Plan — the switch is refused before it
commits and names the modes the agent does offer, rather than reporting success
and failing on the first Send. An agent whose whole catalogue is outside rein's
vocabulary (`review-only`, say) is refused by name too: it offers no mode a
thread could run in, which is not the same as an agent that never named one.

The model is chosen for the new harness rather than carried over, because model
names rarely mean the same thing across providers.

A thread already on a configured ACP agent can switch to a different configured
agent; the agent id is part of what the switch changes.

## When a switch is refused

A switch happens between turns, so these states refuse it with a plain message
instead of splitting work across providers:

- a turn is running (or a prompt is still being handed to the harness);
- a message is queued behind the running turn;
- a prompt is parked waiting for a delivery;
- a rate-limit pause is armed with an auto-resume;
- an approval is waiting for an answer.

A refused switch changes nothing: the thread keeps its harness, its session, its
queued or parked work and its recorded usage limit with its countdown. The
refusal carries the advice that fits it, not a generic "wait for the turn".

The switch itself is one durable decision. The thread row and the divider are
written in one transaction, and only then is the old session ended; a journal
that refuses the write leaves the thread on its old harness with its session
intact. An approval whose session is gone is dropped rather than blocking every
later switch, and is resolved on every client so no approval card or phone sheet stays up
for an answer no session can take. The fallback from a dead native resume (an
imported conversation whose harness exited before it found the session) writes
only its own fields and only on the switch it read, so a Stop and a switch that
land while that write waits are not undone by it. Each approval has a daemon-minted client id, and
the harness's own request id stays private to its session: two agents can both
ask approval `7` without either answer reaching the other's question, and an
answer for a retired approval is refused instead of resolving a newer one.

## Known limits

- An ACP agent configured with a fixed working directory cannot take over a
  thread whose workspace is somewhere else; the switch says so instead of
  silently changing the thread's workspace.
- Switching is not offered while an approval is pending. Answering it first
  keeps the answer in the session that asked the question.
