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

The project id is the one memory uses (ADR-086): `git:<root commit>` for a repository, shared by
every worktree and clone, else a machine-local `path:` key. rein core tells the model how these
rank:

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
- Saving needs the same pairing scope as a setting (admin); reading needs view.

## When a layer is left out

Composition never fails a turn and never truncates:

- When the model's context window is known and your layers together would take more than 5% of
  it, the all-projects layer is left out whole, then the project layer if it alone is still too
  large. The thread says so once.
- A layer that now looks like it holds a credential is left out, with the same notice.
- An unreadable row is skipped.

## Delivery

The block is fingerprinted (`fp`, blake3 of the block). Each thread row records what its provider
conversation was given (`launch_fp`, `effective_fp`, `channel_sent_fp`, `fallback_sent_fp`, the
update already sent this session); all of it is cleared when the conversation is replaced (a fresh
session, a provider switch, Start them fresh, a handoff). Whether a session's harness took the
block through its own channel is answered by that **live session**
(`instruction_channel_applied()`), never decided per harness kind.

| Harness | Fresh session | Resumed conversation, block unchanged | Block changed (edit, delete, rein update) |
|---|---|---|---|
| Claude Code | appended to the system prompt (`--append-system-prompt-file`, 0600) | nothing (the snapshot replays it) | the next plain message carries `<rein_instructions_update>` once per session key |
| Codex, OpenCode, ACP, Antigravity (pending WP05) | `<rein_instructions>` with the first plain message, only when the block has content | nothing | `<rein_instructions_update>` with the next plain message, even when the block is now empty |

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
  `effective_fp` becomes `launch_fp`.
- With no layers, memory off and nothing ever delivered, Codex, OpenCode and ACP threads get no
  prefix; rein's display guidance still reaches them through MCP `initialize.instructions`.
- A non-Claude session is handed the block for its own channel only when it has content or the
  conversation already holds one. Codex `additionalContext`, the OpenCode entries API and
  Antigravity's `_meta` system prompt are WP05; until then every non-Claude adapter answers
  `false` and gets the in-band path above.
- Text generation (titles, commit messages, pull request text) never receives your layers.
- Claude's own subagents are not reached; rein's `spawn_subagent` children run their own sessions
  and get the block like any thread.

## Effective prompt

The **Effective prompt** tab picks a harness and a project and lists what a new session gets: the
harness's base prompt ("managed by …"), the repository files the harness loads itself
(`CLAUDE.md`, `CLAUDE.local.md`, `AGENTS.md`, `GEMINI.md` that exist), then each block with its
source, whether it is sent (or why not: rein core is not sent to a harness without a channel
while there is nothing to add), its size in bytes and estimated tokens, and the channel
("Appended to Claude Code's system prompt" / "Sent with the first message of each session").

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
`crates/rein-daemon/src/server/handlers/instructions.rs`, `apps/ui/src/features/instructions/`.
