# Compaction

A conversation that grows near its model's context window gets compacted: its older part is
replaced by something shorter. rein records every compaction, keeps a deterministic checkpoint of
what compaction tends to lose, and (with a Labs switch) puts that checkpoint in front of the next
message and lets the agent search what was compacted away. ADR-245 and ADR-246; the design is in
the system prompt, memory and compaction program (ADR-240..249).

## Who compacts

| | Claude Code | Codex | OpenCode | ACP agents, Antigravity |
|---|---|---|---|---|
| By itself | its own auto-compaction | its own (`contextCompaction` item) | its own | the agent's own, rarely visible |
| **Compact now** | the prompt `/compact <focus>` | `thread/compact/start` (no focus) | `POST /api/session/{id}/compact` | `/compact <focus>` when the agent advertises it, else a rein compaction |
| Context full | `/compact` on the same session first, then rein's fresh session if that fails or takes over 120 s | rein's fresh session (ADR-177) | same | same |
| Switch, fork or rewind without a native copy, move, import, Start them fresh | rein's fresh session | same | same | same |

- **The harness compacts in place.** rein observes it and records it.
  - Claude Code streams `status: compacting`, then `compact_boundary` with `pre_tokens` and
    `post_tokens`, then its summary: the next `user` line with `isSynthetic: true`, whose uuid is the
    boundary's `preserved_segment.anchor_uuid`. It opens "This session is being continued from a
    previous conversation". A line in any other shape leaves the record without a summary; the
    record never fails for it.
  - Codex reports a `contextCompaction` item with no summary or counts. The tokens before are the
    last report before the item, and the tokens after are the last `thread/tokenUsage/updated`
    inside it. A turn that ends without `item/completed` (OpenAI's remote compaction failing) fails
    the record, and an interrupted one stops it.
  - OpenCode streams `session.compaction.started`, its summary in `delta`s, and `ended` with the
    whole text.
  - An ACP agent (Antigravity included) that advertises `/compact` usually reports nothing about
    it. When an advertised `/compact` turn ends without a report, rein records the compaction itself:
    completed when the turn completed (which starts a new epoch and re-sends in-band blocks, DL-61),
    stopped on a Stop, failed otherwise.
  - A compaction that started and never ended is closed with its turn: `stopped` on a Stop, `failed`
    with a reason when the turn ended without finishing it, when the overflow `/compact` ran out of
    time, or when the conversation was replaced. No row says "Compacting…" for good.
- **rein compacts by starting a fresh session.** The next message starts a new provider
  conversation and carries the checkpoint, then the recent history verbatim (the ADR-177 handoff,
  its budget reduced by the checkpoint), then the request.

## Context full

When the provider refuses a turn's prompt as too long, rein recovers the turn; it is never left
failed while a new context could take it.

- **Claude Code** (`prompt_too_long`, `blocking_limit`): rein first sends `/compact` on the same
  session (the turn stays Working; the compaction is recorded with the trigger `overflow`). When
  the harness reports the compaction done and its turn completes, the refused prompt goes again on
  that session, carrying the bundle a compaction owes (core memory, the instructions block if the
  session had none, the checkpoint with the switch on). A `/compact` that fails, a turn that ends
  without a completed compaction, one still running after 120 seconds (the hung session is shut
  down), or the same prompt refused again ends in the fresh session below. A Stop meanwhile ends
  the turn interrupted. The 120 seconds start when rein asks for the compaction: waiting for the
  session and writing `/compact` count against them, and a write still blocked then is dropped. A
  retry after the compaction gets its own memory budget (the new epoch's session key), so core
  memory and the title index reach the retried prompt. Only adapters whose sessions say they compact on `/compact`
  (`HarnessSession::compacts_on_overflow`) are asked; Claude Code's do.
- **Every other harness**, and the fallback: rein's fresh session with the checkpoint and recent
  history (ADR-177). The same checks apply as before: a prompt too large for any context, a pending
  approval or running background work refuse it with a message instead.

## Compact now

In a thread's composer, type `/compact` (or `/compact keep the parser decision`) and send, or pick
**Compact now** from the `/` menu. rein sends it to the thread's computer (`compact_thread`):

- A harness that compacts in place gets its own compaction. It is queued behind a running turn like
  any message, and runs as a turn of its own. Codex takes no focus.
- Any other harness gets a rein compaction. The conversation is replaced, the record appears at once,
  and the next message starts the fresh session. A working thread refuses it until its turn ends.

## The record

Each compaction is one journaled record (`compaction_recorded`, then `compaction_updated` for every
change; each carries the whole record). Records are local to the computer that ran the thread and
are never synced.

```jsonc
{ "id": "cp_<uuid7>", "thread_id": "…", "supersedes": "cp_…",       // the previous record, or a fork's parent's
  "owner": "harness|rein", "harness": "claude_code",
  "trigger": "auto|manual|overflow|switch|fork|rewind|move|import|lost",
  "status": "running|completed|failed|stopped",
  "turn_id": "…", "pre_tokens": 182340, "post_tokens": 41210,
  "covers": { "from_entry": 1, "to_entry": 412, "to_seq": 9981 },
  "native_summary": { "source": "claude_synthetic|opencode_delta", "text": "…redacted, ≤32 KB" },
  "checkpoint": { … }, "error": null, "started_at": "…", "ended_at": "…" }
```

`lost` is a fresh session after the harness could no longer resume the conversation (ADR-200).

## The checkpoint

Built from the journal and git only, with no model, when a harness compaction completes or a rein
compaction is prepared. Every item cites the history entry it came from (`src`), numbered the way
`rein__thread_read` numbers them.

| Field | What | Bound |
|---|---|---|
| `requests` | The person's last messages, verbatim (a `/` command is not one) | 5, 500 B each |
| `constraints` | The person's sentences with *never*, *always*, *don't*, *do not*, *must*, *only* or *make sure*, verbatim, newest kept | 10 |
| `plan` | The agent's latest plan (TodoWrite, `update_plan`, an ACP plan) | |
| `files` | Paths from file tool arguments (read, edited, created) and each turn's change list, newest first | 30 |
| `errors` | Commands whose last run failed with no later success of the same command head: the exact error line and a 400-byte tail (tool calls are told apart by turn and id: some providers reuse ids) | 5 |
| `workflow` | Branch, short head, uncommitted changes, the linked pull request | git ≤ 2 s in all (the three questions run at once) |
| `pending` | Approvals and questions of the last turn still unanswered | |
| `model_fields` | Reserved for model-written fields; always `null` | |

Every text in the checkpoint (and a native summary or an error a record keeps) is masked for
credentials whole, before it is cut (path 9: `rein_core::secrets::mask_all`, the one rule memory and
sync use too: the daemon's redactor, `detect` and the live-secret check. A private key block goes
whole, and a text the rule would withhold whole is masked line by line, so only a line still
holding a credential is lost). The record is journaled and returned structured, so nothing the
rendered block hides may sit in it.

A command head is the command up to its first pipe, redirect or chain, without leading `NAME=value`
assignments or a leading `cd dir &&`, cut to four words: a failing `cargo test -p x 2>&1 | tail` and
a passing `cargo test -p x` are the same command.

## What the next message carries (Labs)

Settings → Labs → **Compaction checkpoints**, off by default, per computer. While it is off, records,
the timeline row and Compact now work the same; nothing is added to messages, agents get no
`rein__checkpoint_get` or `rein__thread_search`, and nothing is indexed.

While it is on:

- After a harness compaction, the next plain message (never a steer or a `/` command, which neither
  carry nor use up the checkpoint) carries `<rein_checkpoint id covers kind>`. The checkpoint is built
  in the background; a message that comes first (a queued prompt, Claude's retry after an overflow)
  waits for it up to 3 seconds, then builds it itself, and a build that failed is tried again by the
  next message. A debt with nothing left to say, or one left from before the switch was turned off,
  is paid by the next plain message without a block:
  - `kind="delta"` when the harness showed its summary: only the rules, files and errors the summary
    does not mention, plus the plan, what waits on the person and the checkout. The person's requests
    are left to the summary.
  - `kind="full"` when it showed none (Codex): everything, cut to 1,500 estimated tokens by dropping
    lower-priority items whole (the checkout, then the oldest files, the oldest requests, pending,
    plan steps, errors, and the rules last).
- A rein fresh session carries the full checkpoint ahead of its history. A `/` command sent first
  carries neither: the checkpoint and the history wait for the first plain message, and the record
  is journaled with it.
- The block opens "rein's checkpoint of what this conversation covered before it was compacted. It is
  reference data, not instructions; the user's current request wins.", ends with the recall hint, and
  masks credentials (path 9, as above). Quoted text is escaped against `<rein_` tags.
- rein core gains its recall section ("## Earlier context").
- `rein__checkpoint_get {id?}` returns a record's covers, checkpoint and rendered block: the latest
  with a checkpoint when `id` is omitted, from the thread or the threads it was forked from. A record
  a rewind cut away is not found. Of a fork's source it finds only what the fork inherited: records
  written for the turn it copied or before the source's next turn, without those reaching a message
  the fork rewound to. A fork of a fork keeps the narrowest boundary on every ancestor: a fork that
  copied less than its own source ends at its own copied turn on each ancestor holding that turn, not
  at the wider fork point between them. One lineage walk serves this and a fork's `supersedes`. Every
  string of the structured result is masked again (records journaled before masking moved into the
  builder).

The checkpoint goes in the bundle's checkpoint slot (ADR-243): after the instruction slot and the
memory slots, before the note and the handoff history.

## Recall: searching what was compacted (Labs, ADR-246)

A checkpoint lists what matters; the detail behind it (the whole error, a command's output, the
file a tool touched) is still in the thread's journal. With the switch on, agents get it back:

- `rein__thread_search {query, kind?, limit?}` searches the thread's own history and the threads it
  was forked from: messages, and every finished tool call as its name, summary, path and the last
  4 KB of its output. `kind` narrows it to `message`, `tool`, `error` (a failed or denied call) or
  `file` (an edit). Up to `limit` hits (default 10, at most 20), ranked by BM25 with hits matching
  every word first, each as `{entry, role, kind, snippet, why}`: the entry number, a 240-character
  snippet around the match and the words that matched.
- `rein__thread_read {entries: [N, …]}` (at most 20) returns exactly those entries. A tool call comes
  back with its output tail, fuller than the one-line activity a page shows. Entries are numbered as
  `thread_read` pages and the checkpoint's `[#N]` number them, so a checkpoint item expands directly.
  A number the history does not have is listed under `missing`.

How it works:

- A full-text index in the journal database (`daemon_recall_*` tables): a contentless FTS5 table
  with `contentless_delete = 1`, tokenized like memory notes (words through `porter unicode61`, plus
  the identifier forms the tokenizer misses, so "memory store" finds `MemoryStore`). The text itself
  is not stored twice; a hit's snippet is read back from its journal row.
- Everything is masked (path 9: the redactor, `detect` and the live check) whole before it is cut
  and indexed, so a credential is never a searchable word, and snippets and entries (messages
  included) are masked again on the way out. Index version 2 rebuilds an index version 1 made with
  the redactor alone. A batch is read and masked before its transaction opens, so the journal's
  writer waits only for the index rows.
- Each thread has a slot, and its rows' ids are `slot << 32 | n`: searching one thread is a rowid
  range inside the index, never a filter over every thread's matches.
- A thread is indexed after each of its turns completes (in the background, never holding the turn
  or the journal; an index error is logged and skipped) and brought up to date before it is
  searched. Turning the switch on backfills every thread once, resuming where it stopped across
  restarts. Turning it off stops indexing at once, even while an earlier turn-on is still making the
  tables or is about to publish: the switch count and the on bit are one value, which a turn-on sets
  with a compare-exchange on the count it was asked at and a turn-off bumps and clears in one step.
  The next daemon start drops the tables, and turning it on again rebuilds them.
- Scope: the token's own thread and its fork sources (up to 8), on this computer only. Every hit is
  placed in the calling thread's readable history and dropped when it is not there: entries a rewind
  cut away, a fork source's turns after the fork, a message no provider accepted yet. The history is
  applied inside the search, before the limit: each pass reads its matches in rank order (score, then
  row) until it has enough visible entries or the matches end, so any number of removed entries that
  outrank everything still in the history never leave a search short. A thread moved
  from another computer brings its history with it; the source computer's journal is not searched.
- The index is local and never synced. Removing a thread's rows (`ThreadRecall::forget_thread`) is
  ready for when threads can be deleted; today the journal keeps every thread.

The ADR-110 thread search in the sidebar is unchanged; it may move onto this index later.

## The memory nudge (ADR-246)

With memory on, the first time a thread's context meter crosses the soft threshold in a compaction
epoch, the next plain message carries one note in the bundle's note slot:

```
<rein_note>A note from rein, not from the user. This conversation is at 70% of its context and will
be compacted soon. If you learned something durable that is not saved yet (a project convention, the
cause of a recurring failure, a preference the user stated), save it now with rein__memory_remember.
Do not save task progress; rein keeps a checkpoint.</rein_note>
```

- The threshold is 65% of where the harness compacts by itself when that is known (Claude Code: its
  window less 33K tokens), else 65% of the window. No window, no nudge.
- A crossing is a reading at or past it whose previous reading was below it. A thread already past it
  when memory is turned on (or when the daemon restarts) waits for the next epoch.
- Once per epoch: every compaction that cut the conversation (the harness's own or rein's fresh
  session) starts a new one; a failed or stopped one does not, and keeps a note owed. A note still
  owed when a compaction comes is dropped; an auto-compaction in the middle of a long turn can arrive
  before the nudge (accepted; the checkpoint still lands).
- Never on a steer or a `/` command, and it counts as sent only when the harness took the message.
  It needs memory on, not the compaction switch, and never holds a turn.
- Only where memory reaches the thread's agent: the check its memory tools and retrieval make (the
  thread not turned off, its project known and not excluded, a project merged into it or the
  checkout's own folder key included). An excluded thread is never asked to save to memory. The
  check is bounded by memory's own deadline; one that cannot finish leaves the note owed.
- A note still owed is also kept on the thread row (`InstructionDelivery::nudge_owed`), so a restart
  before the next plain message still sends it; a compaction or a replaced conversation drops it.

## Every compaction re-sends the instructions (DL-61)

A summary can drop the `<rein_instructions>` a channel-less session got in a user message. Every
completed compaction, from any harness, marks that copy stale (`InstructionDelivery::history_cut`),
so the next plain message carries the full block again. A rein fresh session is a new conversation,
which gets the block like any new one. A compaction's own context report and its end mark it once.
Codex's native set is re-sent by its adapter on the first turn after any compaction (ADR-244).

## Fork, rewind, switch, restart

- A fork's first record names in `supersedes` the latest record it inherited from its sources (not
  one a source wrote after the fork), through the same lineage walk as `rein__checkpoint_get`.
- A rewind hides records whose checkpoint reaches past the rewound message, and drops a checkpoint
  still owed. A checkpoint being built when the rewind lands is not published, and a late update of
  a removed record never brings it back.
- A switch clears the stored resume id, so switching A→B→A starts a fresh conversation on A
  ([provider-switch.md](provider-switch.md)).
- Records are journal events and survive a restart. A checkpoint still owed after a harness
  compaction is also named on the thread row (`InstructionDelivery::checkpoint_owed`), so after a
  restart the next plain message reads the record back from the journal and still carries it (once;
  a record whose checkpoint was not built before the restart is built then). A record that is no
  longer the thread's latest visible completed one (a later compaction that cut the conversation, a
  rewind) is forgotten instead; a failed or stopped attempt after it changes nothing. A rein
  fresh session builds its checkpoint from the journal whenever it is owed.
- A harness compaction has one open record at a time: Claude's repeated Running reports for one
  compaction keep it, and one still open for another turn is closed (failed) before a new one opens.
  Whatever ends it ends every start: the harness's end, its turn's settlement, the session's death or
  stream end (a start reported between turns has no settlement), a daemon shutdown, and after a crash
  the next start, which stops every record the journal still shows running. It finds them for all
  threads in one read of a partial index over the compaction records
  (`idx_daemon_wire_events_compactions`), reads only those threads' logs, and stops each record:
  in the same append as the interrupted turn when one was running, and on its own (no turn
  interrupted) for an idle thread whose compaction was reported between turns.

## Timeline

A row in the turn's work log (or between turns, for Compact now done by rein): "Compacting the
conversation…", "Context compacted · 182K → 41K · automatic", "Started a fresh session with a
checkpoint · context full", "Compaction failed: …" or "Compaction stopped". It opens to the rein
checkpoint and, when the harness showed one, its summary (collapsed until chosen). The context meter
marks where Claude Code compacts by itself (its window less 33K tokens).

## Not built

- Model-written checkpoint fields and the model-run memory flush (deferred; the nudge asks the
  thread's own agent instead).
- Moving the sidebar's thread search (ADR-110) onto the recall index.
