# Instructions

Settings → **Instructions** holds standing instructions you write once and every agent on the
computer receives, in every harness: one set for all projects and one per project. They have no
Labs switch and work whether or not memory is on (ADR-242).

## Layers and precedence

What a new session gets, in order:

| Order | Layer | Where it comes from | Who edits it |
|---|---|---|---|
| 0 | The harness's own prompt (Claude Code's preset, Codex's base, OpenCode's agent) | the harness | nobody in rein; the Effective prompt tab names it |
| 0b | `CLAUDE.md`, `AGENTS.md` and the harness's skills | the repository and the harness | outside rein; listed read-only |
| 1 | **Your instructions: all projects** | `prompt_layers` row `global` in `memory.db` | you |
| 2 | **Your instructions: this project** | row `project:<project id>` | you; "Don't use my all-projects instructions here" drops layer 1 for the project |
| 3 | **rein rules** (rein core) | rein's code | nobody: locked, always last |

The project id is the one memory uses (ADR-086, ADR-247): `git:<root commit>` for a repository,
shared by every worktree and clone and never moved once assigned, else a machine-local `path:`
key. A project merged into another keeps applying its layer while the head project has none; when
both have one, the head's applies and the editor says **This merged project has two instruction
layers** with **Merge them here**, which appends the other text to this layer and clears the
other. rein core tells the model how these rank:

| Conflict | Winner |
|---|---|
| Your project layer vs your all-projects layer | The project layer |
| Your layers vs `CLAUDE.md` / `AGENTS.md` | Your layers ("follow the user's instructions and mention the conflict once") |
| Your layers vs rein core | Your layers, except for how output is displayed and how rein's tools work |
| The current message vs everything above | The current message |
| Memory or a checkpoint vs a request | The request: memory and checkpoints are data |

The composed block:

```
<rein_instructions scope="global"> … </rein_instructions>                (absent when empty or left out)
<rein_instructions scope="project" name="rein" inherit_global="true"> … </rein_instructions>
<rein_core> … </rein_core>
```

Your text is escaped so it can never close its block or open another of rein's (`<rein_…` becomes
`&lt;rein_…`). There are no variables, and no computer or thread layers.

## Saving

- Each layer is at most **8 KiB** and the layers that apply together at most **16 KiB** (UTF-8).
  A longer save is refused with the size, never cut.
- NUL, bidirectional overrides and isolates, and zero-width characters are removed; line ends
  become `\n`; surrounding blank space is trimmed. Blank text turns the layer off.
- Text that looks like a credential is refused, naming only its kind (an API key, a private key,
  …), never the value (`rein_memory::secrets::detect`).
- Every save names the revision the editor started from. If another window or device saved first,
  nothing is written and the editor shows "Changed somewhere else" with **Load the saved version**
  and **Save mine instead**. Each layer keeps its last 50 versions under **History**.
- **Open in my editor** (desktop only) writes the text to a private file (`0600`, in a `0700`
  folder under your cache directory) and opens it in your default app for Markdown; **Apply**
  reads it back into the editor, and **Save** still checks the revision. The file is removed when
  you save, stop editing or leave the page. The view can read and remove only files rein made
  there.
- Layers are kept per computer. Under **All computers** each computer has its own section.
  With vault sync on (ADR-249) layers are the same on every computer the person trusts, so the
  page edits them once, on the computer in front. A layer edited on two computers at once keeps
  the text rein-connect took first; the other computer's text is kept as a conflicted draft that
  the editor shows beside it, with **Use mine** (saved through the same checks, then synced) and
  **Keep theirs**. Both name the revision in use and the draft that were shown: when a pull kept a
  newer draft or moved the layer on meanwhile, nothing is saved or forgotten and the dialog compares
  again. A merge in the editor clears another project's layer only at the revision whose text it
  merged; one saved since is kept and named. Layers marked local only, and layers of `path:` projects, never sync; a layer
  holding a secret-card value is never sealed (`docs/sync-vault.md`).
- Saving needs the same pairing scope as a setting (admin); reading needs view.

## When a layer is left out

Composition never fails a turn and never truncates:

- When the model's context window is known and your layers together would take more than 5% of
  it, the all-projects layer is left out whole, then the project layer if it alone is still too
  large. The thread says so once.
- A layer that now looks like it holds a credential is left out, with the same notice.
- A stored layer that breaks a save's rules (longer than 8 KiB, or holding hidden control
  characters; one that arrived by sync or from an older build) is left out whole, never cut or
  silently cleaned ("Left out: too long, or holds hidden characters").
- An unreadable row (a column of the wrong type) is skipped; the others still apply.
- The budget uses the window the thread's own model is known to have: the one it reported, else
  the one learned for that model or the proxy catalogue's, on a first spawn too. A reading left
  from another model is not used.
- A project's layer counts when it has text or turns the all-projects layer off: **Don't use my
  all-projects instructions here** on a project with no text of its own still applies.
- A folder's project is checked with git before a cached answer is used, so another repository
  checked out at the same path never gets the old project's layer. When git does not answer, no
  cached answer is used, however recent: the session gets no project layer and a save aimed at the
  folder is refused until git answers again. The editor saves to the project it read.
- The text kept for "View instructions sent" is checked once more against the values rein holds
  at that moment (the patterns already ran on every layer), and is not kept when one matches. An ACP agent's
  1Password values are read before its block is composed, so a layer holding one is left out of
  the session's channel as well.

## Delivery

The block is fingerprinted (`fp`, blake3 of the block). Each thread row records what its provider
conversation was given (`launch_fp`, `effective_fp`, `channel_sent_fp`, `fallback_sent_fp`, the
update already sent this session); all of it is cleared when the conversation is replaced (a fresh
session, a provider switch, Start them fresh, a handoff). Whether a session's harness took the
block through its own channel is answered by that **live session**
(`instruction_channel_applied()`), never decided per harness kind.

"Channel" below means the daemon handed the session the block (`SessionSpec::stable_instructions`):
always for Claude Code, and for any other harness only when the block has content (a layer, or the
memory or recall section) or the conversation already holds one (DL-56). Otherwise a non-Claude
session uses no native channel at all, turns on no experimental API, and answers `false`.

| Harness | Channel | Fresh session | Resumed conversation | Block changed mid-session | After the harness compacts |
|---|---|---|---|---|---|
| Claude Code | `--append-system-prompt-file` (0600, read once at launch; never a memory note) | appended | the snapshot replays the first request's prompt; when it differs, CLI 2.1.267 or newer is started with `--system-prompt-snapshot off --exclude-dynamic-system-prompt-sections`, so the new file applies, and both flags go on every later spawn of that conversation (ADR-243); an older CLI gets `<rein_instructions_update>` with the next plain message | `<rein_instructions_update>` once per session key (the file is read once at launch) | `effective_fp = launch_fp` (VT-12) |
| Codex ≥ 0.179 | `turn/start.additionalContext` entries `rein_instructions_1..n` (kind `application`, ≤ 4,000 bytes each), `experimentalApi` asked for only by this session | with the first turn; every set opens with "From rein: this supersedes any rein instructions given earlier in this conversation." | sent again with the first turn; Codex records an identical set once | the new set goes with the next turn (the daemon hands the session the current block before every prompt); a revert to a set Codex already holds goes as `<rein_instructions_update>` | the current set is sent again with the first turn after any compaction (never the launch block once it changed) |
| Codex, refused | Codex answered `-32600 "turn/start.additionalContext requires experimentalApi capability"` (or an unknown-field error) | the same turn is sent again without the field and with `<rein_instructions>` (in a resumed conversation, `<rein_instructions_update>`) in front of its text; the channel is off for the rest of the session and, until the daemon restarts, for every later session of that Codex install and version | | in-message rules below | |
| OpenCode ≥ 2.6.4 | `PUT /api/experimental/session/{id}/instructions/entries/rein` `{"value": block}` (204) | put on session open | put again; OpenCode itself tells the model a changed value supersedes the previous one. An emptied block is put as rein core alone, never deleted | the entry is put again before the next prompt; if that PUT fails, `<rein_instructions_update>` with the next plain message (and the entry is not tried again that session) | the entry stays (VT-3) |
| Antigravity | `_meta.antigravity.systemPrompt.append` on `session/new` and `session/resume`, when `agentCapabilities._meta.antigravity.systemPrompt.append` is advertised | on `session/new` | on `session/resume` (preferred over `session/load` while a block is due); the new value replaces the old one | `<rein_instructions_update>` with the next plain message | unaffected: a system prompt, not history |
| Generic ACP agent | `systemPrompt: {mode: "append", content: [text]}` on `session/new` and `session/resume`, only when `sessionCapabilities.systemPrompt` is advertised (no installed agent does yet) | on `session/new` | on `session/resume` | `<rein_instructions_update>` with the next plain message | |
| Everything else (OpenCode ACP, older CLIs, a refused or failed channel) | none: the in-message path | `<rein_instructions>` with the first plain message, only when the block has content (a Claude Code session whose append failed gets it even with rein core alone: nothing else carries its display guidance) | nothing when the conversation already follows this block; otherwise `<rein_instructions_update>`, also when the block it follows came through a channel this session lost (an entry whose replacement failed, a downgraded CLI) | `<rein_instructions_update>` with the next plain message, even when the block is now empty | the next plain message carries the block again |

The per-prompt `system` field of OpenCode's prompt API is never used (OpenCode drops it silently),
and neither is Codex's `developerInstructions` (ignored on resume). A channel that replaces what the
conversation held (every non-Claude channel; `instruction_channel_replaces()`) leaves a resumed
conversation on the launch block, so a restart after an edit sends nothing in the message, with one
exception: a block a message gave the conversation that is not the launch block stays in force,
because nothing the resumed channel adds lands later in history (Codex records an identical set
once, an unchanged OpenCode entry adds nothing, Antigravity's resume value is a system prompt). The
next plain message then carries one `<rein_instructions_update>`. Before every prompt the daemon
hands the live session the current block (`refresh_instructions`), so a set re-sent after a
compaction or in a refusal's re-send is never one that was since edited, deleted or found to hold a
secret. OpenCode's entry puts the conversation on a changed block at once; Codex only stages it, and
the conversation is recorded on it when the turn that carried it is accepted (a `/compact`, a failed
start or a restart in between changes nothing). The same holds for Codex's launch set
(`instruction_channel_staged()`): a spawn records nothing until its first turn that carries the set
is accepted, so a resumed session whose first turn compacts or fails to start leaves the
conversation on the block it held, and a later session without the channel still withdraws it. Every write of a block is checked against the values
rein holds at that moment: the daemon checks again under the session lock and at the message write,
and Codex asks the same check (`guard_instructions`) when it builds a due set, before a refusal's
re-send and before a capacity retry; a flagged block is withheld and the next prompt carries a clean
one. A generic ACP
agent that can neither load nor resume opens a new conversation on every restart
(`opened_new_conversation()`), so its delivery record starts over and its first plain message
carries the block again. Each adapter reports what it delivered by itself with
`HarnessEvent::InstructionsDelivered { fp, via }`; a report that the block went in the message
(a refusal) turns the session's channel off in the effective view too.

**MCP `initialize.instructions`.** The rein hub's instructions carry the display guidance for every
harness except Claude Code, whose appended prompt already has it in rein core. Codex does not
surface server instructions (VT-5); OpenCode does, but drops them when the hub disappears, so rein
core stays in OpenCode's entry too and the duplicate is accepted.

- An update always carries the **full** block: every layer, an empty one written explicitly
  (`<rein_instructions scope="global"/>` means "no all-projects instructions now"), and rein core.
  Each rein block opens with a fixed sentence saying it comes from rein, not the user.
- A native rewind (editing an earlier message) can remove the message that carried the block, so
  the delivery record is marked stale (`InstructionDelivery::history_cut`, which compaction will
  reuse) and the next plain message re-sends the full block.
- An update also goes when the conversation was last given another block in a message (an edit
  reverted, a layer deleted after an update), even if its own record matches the current block.
- A thread from before ADR-242 has no recorded fingerprint. It gets an update only when there is
  something to say (a layer, or later the memory or recall section), so upgrading with nothing
  configured changes nothing.
- Never on a steer or a `/` command: the block waits for the next plain message. The journal keeps
  exactly what you typed.
- After Claude Code compacts, it re-records its prompt from the running process's launch text, so
  `effective_fp` becomes `launch_fp`. The row also keeps `snapshot_fp`, the prompt Claude's own
  record holds (the first request's, replaced by the launch block at each compaction), and
  `snapshot_off` once a spawn used the flag: a spawn without it (an older or downgraded CLI) runs
  on `snapshot_fp`, so the update fires when that is not the current block (ADR-243).
- Every compaction, on any harness, marks what a session without a channel was given in-band as
  stale, so its next plain message carries the full block again: the summary may have dropped it.
- While memory is on, rein core ends with the memory section (instructions for the memory tools,
  never a note), which is part of the fingerprint: turning memory on or off sends each
  conversation one update. Notes themselves go with messages ([memory.md](memory.md)).
- A layer holding a live secret value (a secret card's value, rein's own tokens) is refused at
  save and, if one is already stored, left out at composition with a notice, like one a
  credential pattern catches.
- With no layers, memory off and nothing ever delivered, Codex, OpenCode and ACP threads get no
  prefix and no native channel; rein's display guidance still reaches them through MCP
  `initialize.instructions`.
- Text generation (titles, commit messages, pull request text) never receives your layers.
- Claude's own subagents are not reached; rein's `spawn_subagent` children run their own sessions
  and get the block like any thread.

## Effective prompt

The **Effective prompt** tab picks a harness and a project and lists what a new session gets: the
harness's base prompt ("managed by …"), the repository files the harness loads itself
(`CLAUDE.md`, `CLAUDE.local.md`, `AGENTS.md`, `GEMINI.md` that exist), then each block with its
source, whether it is sent (or why not: rein core is not sent to a harness other than Claude Code
while there is nothing to add), its size in bytes and estimated tokens, and the channel
("Appended to Claude Code's system prompt", "Developer context in Codex's conversation", "Kept with
the OpenCode session as its instructions", or "Sent with the first message of each session"; a live
thread whose session took no channel shows the last).

Under the blocks, **Try a prompt** shows what memory would add to the first message of a new
session in the picked project for a prompt you type, and why: core notes, the title index, the
notes that matched and passed the gate (with reasons and scores), those left out, and the text as
sent. It records nothing. See [memory.md](memory.md#memory-as-text).

Under the composer, a thread whose instructions are in force shows **Instructions** (current) or
**Update goes with your next message**; its popover shows **View instructions sent** (the text
rein kept for that fingerprint, 30 days after its last use) and **Edit instructions**.

## Protocol

`ClientRequest::Instructions { request }`, answered while memory is off (`hello.instructions`):

- `get { layer }` → `instruction_layer` (an unsaved layer is empty, revision 0)
- `put { layer, body, inherit_global?, base_revision }` → `instruction_put { outcome: saved | stale | refused }`
- `history { layer }` → `instruction_history`
- `effective { harness, workspace_path?, project_id?, thread_id? }` → `instructions_effective`

A layer is `{kind: "global"}`, `{kind: "project", project_id}` or `{kind: "workspace",
workspace_path}` (the daemon resolves the folder's project).

## Storage

`crates/rein-memory/migrations/0005_prompt_layers.sql`: `prompt_layers`, `prompt_layer_revisions`
and `instruction_snapshots(fp, text, created_at)`, the last pruned 30 days after a snapshot was
last used. Code: `crates/rein-memory/src/layers.rs` (store),
`crates/rein-daemon/src/instructions/` (validation, composition, rein core, the delivery rule),
`crates/rein-daemon/src/server/handlers/instructions.rs`, `apps/ui/src/features/instructions/`;
the native channels in `crates/rein-harness/src/instruction_channel.rs`, `codex/instructions.rs`,
`opencode.rs` (`put_instructions`) and `acp/session.rs` (ADR-244).
