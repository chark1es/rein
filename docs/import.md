# Importing Claude Code and Codex conversations

rein can read the conversations Claude Code and Codex already saved on this
machine and turn them into threads. An imported thread keeps its transcript,
title, harness, model and working folder; its first new message starts a real
session so you can carry on where you left off.

Nothing here writes to the harnesses' folders. rein only reads their transcripts,
and removing an imported thread never touches them.

## Import one conversation from a thread

Turn on **Move and import threads** in Access settings for the computer
that holds the conversation. Ask a full-access agent to find it with
`conversation_import_scan`. The first call lists projects. A second call
with the chosen `project_key` lists individual sessions. Pass that key and
the exact `session_id` to `conversation_import`. Omitting the ID picks the
most recent session in the project. If a newer transcript's folder is
still unknown after the search, rein stops. Scan again or name the exact
session ID to rule out unrelated transcripts. If the full transcript names another
session or project, rein stops before creating a thread or sending the
optional prompt. When a session was imported earlier, rein also checks
that the existing thread still belongs to the selected checkout before
returning it.

The picker and named import check the same 1,999 newest transcript files
in order. A named lookup can use the last slot in its 2,000-file allowance
to check an older file that carries the requested ID in its name. A renamed
copy shown in the picker still takes precedence over an older file.

A new thread starts with approvals required. An optional `prompt` continues
the conversation, so finish any work in the original app first. Repeating
the import reuses the thread but sends the prompt again. Omit the prompt
when checking whether the import succeeded. For a named session the imported
history is a snapshot. A second import does not append messages written later
in the original app.

The agent import tool skips sessions already used by rein, including those retired by a
worktree move, rewind or provider switch. This history begins when the updated daemon first
opens the journal. It cannot recover session IDs that had already been discarded.
A project scan reads the ownership list once. In the transaction that creates
the thread, rein checks the provider and session ID from the full transcript
against both active and retired sessions.

## Where conversations come from

- **Claude Code** reads `<CLAUDE_CONFIG_DIR>/projects/*/*.jsonl`, defaulting to
  `~/.claude/projects`. `CLAUDE_CONFIG_DIR` is resolved the way Claude Code
  resolves it (a `~` is expanded; a relative value is taken from the process's
  working directory) and an override that cannot be resolved is reported in the
  import list instead of being ignored.
- **Codex** reads `<CODEX_HOME>/sessions/YYYY/MM/DD/rollout-*.jsonl` and
  `.jsonl.zst` rollouts, defaulting to `~/.codex/sessions`. `CODEX_HOME` is
  resolved the same way. Compressed history needs the `zstd` command on
  the daemon's PATH. If it is missing, the scan warns. A compressed
  rewind still takes precedence over the turns it discarded. To name a
  conversation, rein looks up the latest nonblank name saved for that exact session ID in the last 4 MiB of
  `<CODEX_HOME>/session_index.jsonl`. Without a match it uses the first
  request. A later import leaves the existing thread's name alone.

rein scans both folders together and uses the newest copy of each session
before applying project limits or retry order. A Claude file with only
sidechain or setup records cannot hide the main conversation. A Codex rewind takes
precedence over the original when their write times are equal. If a rewind
cannot be imported, rein leaves the session unclaimed. Repair the rewind
and try again. This prevents discarded turns from returning.

The project key identifies the main checkout by its canonical path.
Linked worktrees and subdirectories share that key. Two clones of the same
GitHub repository appear separately, even when both display the same
`owner/name`. Folders outside Git appear under "Other folders". A folder
and a symbolic link to it count as one project. Outside Git, visits to
subfolders keep the conversation in its original folder unless it enters a
separate checkout. If the initial folder has disappeared, the picker looks
for the first usable folder later in the transcript and warns about the gap.
If none is found, the conversation stays out of the picker.

Conversations that visit `~/Downloads` are excluded even if they started in
the home folder. This includes a symlinked Downloads folder and paths with
a Windows extended-length prefix. Both project
and individual imports check the full transcript and skip conversations
that switch between different checkouts. If a folder in the history cannot be resolved,
rein keeps the messages and the last usable folder, then checks that folder
again before import. A warning means rein could not tell whether the missing
folder belonged to another checkout. Review the conversation before continuing it.

An imported conversation from a linked worktree keeps the worktree as its
working folder, because that is where a native resume has to run. It is listed
under the main checkout's project: the association is saved with the thread, so
it survives a restart.

The import list is built from what was actually found. An empty list means no
transcripts are there — rein never invents placeholders.

## What is read from each conversation

Import is best effort and keeps the useful conversation without tool noise:

- the first user request, plus the newest visible user and assistant messages,
  200 messages in total;
- each kept message's timestamp;
- the conversation's title and working folder, and its model when the transcript
  records one.

Leading Claude commands and context blocks do not take the first request’s
place in a long conversation. If a conversation exceeds 200 visible
messages, a notice at each gap names the omitted message numbers and the
original total. These notices remain in
the thread after a restart. Search and agent handoffs skip them.

Tool calls, attachments, reasoning and harness setup context are left out. For
Codex, a turn's canonical user event wins: when its text matches a response copy
that names a valid turn id, every response copy with that id is dropped — the
generated environment block and the project's private AGENTS.md instructions
included — and a copy that exactly repeats the canonical text is dropped too. A
turn with no canonical event keeps its context, and a copy whose turn id names
another turn is kept, so a repeated prompt after an aborted turn loses neither
turn's text. The canonical prompt itself is kept exactly as written, its leading
indentation and trailing newline included; only the comparison used for dedupe
is trimmed. A rewound Codex rollout declares a byte prefix of the rollout it
replaced, and that prefix streams before the rollout's own records, so the
original request and reply stay in the imported conversation; when the prefix
is missing the rollout is imported on its own. Each predecessor must identify the
expected session in its own header. A mismatch stops the import, even when the
file name and byte offset look right. If the original working folder is gone,
rein keeps the messages and warns when a later folder identifies the checkout.
Offsets for compressed history count decoded bytes. A corrupt or truncated
compressed stream, including a rewind base, stops that import before a thread
is created. Both the decoded rollout and its inherited history count toward
the project byte limit.

For Claude Code, rein recognises a harness element by its content block.
A command or notification must be complete, so a prompt that
merely begins with `<task-notification` is still a prompt. Slash commands and
`!` shell commands are kept exactly as typed, while their output, background
task notices and interruption markers are not. A conversation that only ran
commands is skipped; one whose person asked something is kept even when no reply
arrived yet. A request queued while Claude was answering stays where it was
written. Errors marked by Claude as synthetic stay out of the transcript
and the handoff. A reply without model information is still kept. For a title,
rein prefers a saved custom or AI title (up to 200 characters), then the
first real request. It skips complete leading system reminders and IDE
context when naming the thread and keeps them in the message.

Malformed records are ignored, and unreadable or empty conversations are skipped.
Records are streamed one at a time: a record larger than the text worth keeping
is read past its attachment or tool output, so a short prompt is never lost to a
screenshot beside it. Discovery reads the same streamed records, so a prompt
sharing a record with a multi-megabyte attachment is still offered. A conversation
is skipped with a warning when its transcript is over 4 GiB, when the kept text
and metadata need more than 32 MiB, when any single record is longer than
48 MiB (including a tool result or attachment), or when it has more than 100,000
message records. Setup and accounting records do not use the message allowance.
A separate ceiling of 1,000,000 lines bounds decoding work, including malformed
lines and any inherited rollout history. Retention stops the moment the kept
text limit is crossed. The kept window and a turn's pending text are released
at once, so one oversized conversation cannot grow memory toward the size of
its file.

Each import attempt reads at most 100 conversations and 4 GiB per project,
newest first. Only conversations with a visible request or reply that have
yet to be imported count toward these limits. Discovery
looks past the first 200 lines when it has seen only setup or commands,
when a transcript has yet to name its session, or when it has yet to name
a usable folder. A renamed copy therefore appears under its original
session ID when one is available.

Across both formats, one scan reads up to 256 MiB of additional decoded
data to find missing folders, newest conversations first. If that runs
out, the next scan gives unfinished searches priority. A folder more
than 256 MiB beyond a single preview remains out of reach.

Scans and starts run in the background so the connection can still handle
other requests. The daemon keeps up to 4,096 small previews in memory and
reuses them while each file's path, size and modification time match.
It also remembers a transcript that names no folder. If a missing folder
returns or the chosen folder disappears, the next scan reads that preview again.
Import reads the transcript again and checks its identity before creating
a thread. If the full read fails or reveals a different project or session,
the next scan reads a fresh preview even if the size and time stayed the same.
The daemon rechecks a remote client's permissions before starting
an import and before sending its reply.

Command-only files leave room for older requests and are checked again on
the next scan. If the full read or import fails, the daemon gives untried
files priority on the next project import, then retries failures in order
of their last attempt, oldest first. It remembers up to 2,000 failed
file revisions per project until restart. A change in size or modification
time makes a file eligible as a new revision.

Once a project's quota is full, rein normally stops reading heads in that
Claude Code folder. For a project with pending retries, rein checks the
remaining previews to identify the newest copies before reordering files.
The full import still has the same limits. Previously imported transcripts still count toward the project
total, including those that name no session ID. A path-keyed
transcript counts only while its size and content fingerprint still match what
was imported, so one that grew or was rewritten is not counted as the old file;
every claim stored for the path is checked, so a transcript imported, rewritten
and imported again, then restored to the version imported first, still counts.
That shortcut is per
Claude Code folder, because its folder names the working directory. Codex
rollouts live in date folders shared by every project, so each rollout is still
peeked at its head to learn which project it belongs to, and its full transcript
is read only while that project's quota allows. The list says when a limit was
reached.

## Importing

**Add project → Import** lists what was found. Git repositories active in the last
30 days with at least three conversations are checked already; **Review all**
shows everything, with **Select all** and **Select none**. A project that is
already in rein is not checked again.

An import creates one thread per conversation. A new project is added only
after its first thread is created. The same transaction records the project
folder until registration succeeds. If the daemon stops between those steps,
it checks pending registrations alongside workspaces at startup, under one
three-second deadline. No transcript is read again. An unavailable drive
or a timeout leaves registration pending for the next start. A missing
folder under a reachable parent ends the retry. The thread is kept.
Removing a project after registration keeps it out of the sidebar.

Each source file's identity (its session ID, or its path with size and
content fingerprint when it names none) is recorded, so running the import
again only adds conversations rein has not seen. The stored identity names the
kind of claim it is — `session:` before a session id, `path:` before a file — so
a session id that is spelled exactly like a path key still counts as the session
it is. A database written before kinds were stored is upgraded once, inside one
write transaction when the journal opens: every claim is read first and written
back under its own key with its own thread and path, so two claims can never
merge, and a session whose id is spelled like a path key takes its kind from the
import metadata its thread already stores. The full parse must confirm the ID
found during discovery, even when the file still has its previous size and
modification time. The scan also checks each transcript against the journal
so an imported conversation is not offered again. A transcript that named no
id keeps its path, size and content fingerprint as its identity, so one that
keeps growing is offered again as a new conversation. The stored identity hides
a transcript by path only when the head names no session of its own, or names the
same one. A path that now holds a transcript with a different explicit session id
is offered as a new conversation, so replacing a file in place never hides what
it became. A source is claimed and its
thread written in one transaction: two copies of a conversation in one run, two
runs at once, or a crash between the claim and the write cannot produce a second
thread. Progress appears in the dialog, with any limit a scan hit, and the import
runs in the daemon, so you can close the dialog or leave the view; reopening it
shows the current counts. Imported threads land in Done without raising a hand,
with each message's original time, and a restart restores that finished state
and sorts the thread by its newest imported message rather than the moment rein
wrote it.

A long replay crosses a paired connection without shortening anything: the
daemon sends a thread's history in bounded pages, and a frame too large for the
secure transport is split into chunks the client joins before reading it, so a
600 KiB prompt stays whole. The journal decides where each page ends from its
stored byte budget and its event cap, and one statement returns both the page and
whether anything follows it, so a replay is a consistent snapshot and asking for
the next page reads one page rather than the rest of the thread. The lookahead
row that says a page has more returns only that flag: each row is measured with
`octet_length` and a body is read only for the events the page accepted, so a
tiny page followed by a 32 MiB event never reads that body. A
page of history written by an older daemon can therefore end at a different
event than it used to, but every event still arrives once and in order.

## Continuing an imported thread

An imported thread has no live session. Its first new message starts one, in the
conversation's original working folder:

1. **Native resume first.** When the transcript records a session id the harness
   can resume, rein asks the harness to resume it (`--resume` for Claude Code,
   `thread/resume` for Codex). That resume is spent once the session starts:
   after that the thread continues on its own live session, so a later startup
   that dies before reporting a session fails that turn as any other thread
   would instead of replaying the imported history over the turns made here.
2. **Handoff when that fails.** If the harness cannot find or resume the saved
   session, rein retries the same turn with a bounded handoff of the saved
   history followed by your exact request. Your new message is never shortened.
   A harness that reports success and then exits before it reports a session —
   Claude Code's real behaviour for a bad `--resume` — is treated the same way:
   the dead id is cleared and the turn is retried once with the handoff. A Stop
   that lands while the retry is deciding ends the turn interrupted instead of
   starting anything.

The handoff keeps the original request and the newest messages, in order, with
their roles. The turn's own request is never part of that history block, even
though it is already in the journal by then: it reaches the agent once, as the
request that follows the history. A message still waiting behind the running turn
is not history either: every queued prompt is left out by its recorded id, so it
arrives once, as its own turn. An import with no session id to resume owes this
history from its first turn, even when the new session reports its own id before
the first prompt is delivered. The handoff is bounded in UTF-8 bytes: 16,000
by default, clamped to 1,024–64,000. Set `REIN_HANDOFF_BYTES` on the daemon to
choose a different size.
A row imported by an older daemon, with no native resume and no durable handoff
flag, gets that flag backfilled on the first restart, so its history is not lost
by the upgrade. The thread's receipt names the import source even after the
thread has switched harness: the label says where the conversation came from,
not which provider runs it now, and it stays there for a conversation whose only
rows are your own messages (no assistant turn has been written yet).

The budget covers the whole handoff — the header, every message as it is
serialised, the lead-in and your new request — so the saved history never pushes
your request past it. An entry too large to fit is
skipped so other messages can still travel. When that happens, the agent gets
a pointer to the missing history in this thread. The
history is read from the thread's journaled messages, the one copy rein keeps
(the imported origin holds only the source facts), so the handoff still works
after a restart without a second transcript being stored. Once the retry opens a
session, later messages resume that session normally.

The handoff builder lives in `crates/rein-daemon/src/handoff.rs` so provider
switching and forking can reuse it. A harness switch uses the same builder and
budget today; see [docs/provider-switch.md](provider-switch.md).

## Privacy

- Transcripts are opened read-only; rein never modifies, moves or deletes them.
- Message text is never logged. Import warnings name folders or say that a
  transcript could not be read, not what it said.
- Token-shaped strings in kept messages and titles are redacted with rein's
  existing redactor before anything reaches the journal.
- Import requests need the `approve` scope; scanning needs `view`.
