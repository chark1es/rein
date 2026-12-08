# Skills

A skill is a directory with a `SKILL.md` entry point plus any references,
scripts and assets the model should read. rein keeps one registry per user,
installs each skill into the harnesses the user chooses, and syncs the same
content-addressed versions between machines through `rein-connect`. The design
is recorded in [ADR-034](decisions.md#adr-034-skills-are-content-addressed-bundles-installed-as-marked-copies)
and [ADR-035](decisions.md#adr-035-connect-is-a-sync-mailbox-the-registry-decides-causality).

## The bundle model

`SKILL.md` must exist. Its flat YAML frontmatter supplies `name` and
`description`; when `name` is absent the directory name is used. Everything in
the directory is part of the bundle except:

- `.rein-managed`, the ownership marker;
- `.git` and `.DS_Store`;
- symlinks, which are skipped with a warning because they can point outside the
  selected directory.

The canonical manifest lists every remaining file by relative path, size,
BLAKE3 digest and executable bit, sorted by path. The version id is the BLAKE3
digest of a canonical JSON encoding of that manifest. Nothing machine-specific
(path, mtime, owner) enters the hash, so the same directory imported on two
machines has one version id. Changing one byte changes the version.

Limits are deliberately small because skills are documents and scripts, not
media: 16 MiB per bundle, 4 MiB per file and 512 files. A bundle is stored once
under `<data_dir>/skills/bundles/<version>`; SQLite metadata lives in
`<data_dir>/skills/registry.db`.

## Harness layouts

All four supported harnesses read a native `SKILL.md` directory. The table is
the contract the installer implements; it is also returned to the UI as
`SkillHarnessAvailability`.

| Harness | User scope | Project scope | Verified |
| --- | --- | --- | --- |
| Claude Code | `~/.claude/skills/<name>/SKILL.md` | `.claude/skills` | Yes, 2.1.323: a managed copy was installed and `/skill-name` resolved in a real session |
| Codex | `$CODEX_HOME/skills` (default `~/.codex/skills`) | `.agents/skills` | Layout and CLI (`codex-cli 0.168.0`) inspected; not exercised by an automated pickup test |
| OpenCode | `$XDG_CONFIG_HOME/opencode/skills` (default `~/.config/opencode/skills`) | `.opencode/skills` | Layout and `opencode v2.2.7` inspected; it also imports `.claude/skills` and `.agents/skills`. Not exercised by an automated pickup test |
| Antigravity | `~/.gemini/config/skills` | `.agents/skills` | Layout and `agy 1.5.8` inspected; `.gemini/skills` is checked before `.agents/skills`. Not exercised by an automated pickup test |

`$CLAUDE_CONFIG_DIR`, `$CODEX_HOME` and `$OPENCODE_CONFIG_DIR` override the user
roots. Project roots are reported but not installed into: user scope is the only
path every harness reads without a workspace trust decision.

A user could point one harness at a directory this table does not know about.
That is not guessed at. The trait-shaped installer and the availability payload
leave room for an instructions-file fallback later, but none is needed today.

## Skills in the composer

The composer's `/` menu lists skills for two harnesses, next to their own commands
([ADR-119](decisions.md#adr-119-one-composer-with-the-harnesss-commands-references-and-a-prompt-stash)):

- **Claude Code**: skills from its user folder above and the project's `.claude/skills`, inserted as
  `/name`.
- **Codex**: skills from its user folder above and the project's `.agents/skills`, inserted as
  `$name`.

OpenCode and Antigravity list none of these skills in the menu, though they still load the
skills rein installs for them. Antigravity, like any ACP agent, shows only the commands its session
advertises; OpenCode shows none. A skill rein installs shows up in the menu once its managed copy is in place,
like any other.

## Installing and ownership

An install copies the bundle to `<user-root>/<skill-dir-name>` and writes
`.rein-managed` beside it:

```json
{
  "managed_by": "rein",
  "skill_id": "sk_…",
  "skill_name": "release-notes",
  "version": "…",
  "harnesses": ["codex", "antigravity"],
  "installed_at": "2026-01-01T00:00:00Z"
}
```

Copies, not symlinks, are used because the marker must travel with the copy and
because Codex and Antigravity can share `.agents/skills`: one copy records both
owners and removing one harness keeps the copy for the other.

Ownership rules:

- A directory without a marker is **user-owned**. rein never overwrites,
  updates or removes it; enabling the skill reports a conflict-style error
  naming the path.
- Updating a skill replaces only managed copies and keeps the marker's harness
  list.
- Removing a skill removes only matching managed copies. Unresolvable files are
  logged and the registry row is tombstoned.
- Enable/disable is per harness **and per machine**. Disabling uninstalls the
  managed copy but keeps the registry row; enabling reinstalls it. The Skills
  screen shows this as one menu per skill listing the four harnesses, each with
  the version of its copy; a copy that differs from the registry is marked.

The registry can add a skill without installing it (`harnesses: []`), which is
useful when the user only wants the version available on another machine.

## Sources

`SkillsAdd` and `SkillsUpdate` accept one of:

- `local_folder`: a directory on the daemon host; the absolute path is recorded.
- `git`: a URL, a commit and an optional subdirectory. The daemon clones with
  `--no-checkout`, checks out the exact commit, resolves the full id and refuses
  a moving branch. The resolved commit is recorded with the version.
- `harness_dir`: a directory owned by a harness, recorded together with that
  harness.
- `connect`: applied by sync, not accepted as a manual source.

`name` on `SkillsAdd` rewrites the `name:` line and the manifest before hashing,
so the renamed bundle has its own version.

## Import

`SkillsImportPreview` scans every configured user and project root, reads each
`SKILL.md`, hashes the directory and compares it with the registry:

- a new name is importable;
- the same name at the same version is a **duplicate** and becomes a no-op;
- the same name at a different version is a **conflict**, with the reason shown
  in the preview.

`SkillsImportCommit` takes the candidate ids from a preview but rescans by id
before writing. A directory that changed after the preview cannot be imported
under its old hash. Duplicates are skipped, conflicts become registry conflict
rows, and everything else is inserted. Import only reads harness directories; it
does not silently reinstall over them.

## Conflicts

A conflict stores the existing version, the rejected candidate, its source and a
reason. `SkillsConflicts` lists them with the ids the resolve request expects.
`SkillsResolveConflict` supports:

- `keep_local`: discard the candidate;
- `keep_remote`: replace the registry version and reinstall enabled copies;
- `keep_both`: rename the candidate with a short version suffix and insert it.

Import conflicts and sync conflicts use the same table and the same screen.

## Sync through connect

The daemon is the authority; `rein-connect` is a per-user mailbox. A push sends
every local entry (including tombstones) with a version vector keyed by the
registry's stable machine id. The vector's clock is the registry's monotonic
revision, so two machines cannot reuse the same counter.

The relay validates that every payload reconstructs its manifest and hashes to
the advertised version. It then stores the bundle envelope-encrypted with the
connect KEK and an AAD binding `user_id`, `skill_id` and `version`. Name,
description, version, vector and ETag stay plaintext so causality can be
compared without decrypting content.

Causality rules:

- an incoming vector that dominates the stored vector is applied;
- a vector dominated by the stored one is rejected and recorded as a conflict;
- concurrent vectors use `updated_at` as last-writer-wins and record a conflict
  on the relay; the losing daemon also records a local, resolvable conflict
  from its rejected bundle;
- the same version is acknowledged without a write even when the other machine
  has a newer local revision.

A pull takes an opaque cursor derived from a per-user, commit-ordered sequence
and returns every entry after it, including deletions. A tombstone removes the
registry row but still leaves managed copies removable by the normal remove path
on each machine. Sequence numbers are assigned while holding a per-user clock
row lock that is released only at commit, so a slow push cannot have its older
number overtake a fast one that commits first; a pull can therefore never
advance past an entry that is still uncommitted. The cursor is persisted in
`skill_state`, so an incremental sync survives a daemon restart.

### Secret scanning

Before the first byte leaves the machine the daemon scans the exact bytes that
would be pushed. It matches PEM private keys, AWS access key ids, GitHub, Slack,
Stripe and provider API keys, JWTs and generic credential assignments. A finding
blocks the sync with `Blocked` state and a hint naming the file and line. This is
a visible refusal, not a network error: fix the skill or remove it from the
registry and sync again.

### Offline and signed-out

`SkillsSyncNow` always returns a status. Skill sync runs under the **daemon's**
rein-connect session, which signing in on that computer's desktop app creates
(ADR-096), as `reind login --connect <url>` does; signing in on a phone or in a
browser does not sign any daemon in. With no session the
state is `SignedOut`; when connect cannot be reached it is `Offline`. Registry
and installed copies still work locally either way.

The daemon always gives the skill service its connect client. The client
re-reads `connect-credentials.json` before each sync and on each status check,
because `reind login` and `reind logout` run in a separate process while the
daemon keeps serving (before ADR-076 the session was read once at startup, so a
sign-in after the daemon started still showed "not signed in"). When the
session changes it also re-reads the proof key: a `reind login` after connect
revoked the device rotates that key first. `SkillsList`
returns the current status in `inventory.sync`, and a background check every
15 seconds publishes a `SyncStatus` event when sign-in changes, so the Skills
screen follows a sign-in or sign-out without a restart or a manual sync.

## Managed mode

A **Labs** feature: Settings → Labs → **Manage skill folders with rein**, off by
default and per machine. While the switch is off the Skills page has no managed
controls, the daemon runs no sweep and refuses `SkillsManagedPreview` and
`SkillsSetManaged`; `SkillsSetManagedLabs` turns it on or off, and off also
turns managed mode off and puts set-aside folders back. See
[ADR-076](decisions.md#adr-076-managed-skills-rein-decides-what-each-harness-sees-and-moves-the-rest-aside)
for why it is Labs-only.

When it is on, each harness's user skill folder
holds exactly the skills selected for that harness in rein
([ADR-076](decisions.md#adr-076-managed-skills-rein-decides-what-each-harness-sees-and-moves-the-rest-aside)).

### How rein removes files

rein deletes only a copy it can rebuild: a managed folder whose files are
exactly a stored registry version and nothing else. Every other folder is
**set aside**: renamed (or, across filesystems, copied, compared and only then
removed) into `<data_dir>/skills/disabled/<id>/`, byte for byte, `.git`,
dotfiles and links included. The only delete is of a set-aside entry the user
confirmed, and it runs only while the entry still has the digest recorded when
it was moved. rein never writes through a symbolic link: a link is moved or
deleted as a link and its target is untouched.

This also applies outside managed mode, so updating, deselecting and removing a
skill are never worse than before: rein used to delete the old copy outright;
now it renames the copy to a hidden sibling, checks it there, and deletes it only
if it is still exactly the stored version. Otherwise it goes back and is set
aside (listed under Moved aside, restorable). The one remaining window is a
process that already has the folder open writing into the hidden sibling during
the check. A `.rein-managed` entry that is a link is never read or written
through, and markers are written to a new file and renamed into place.

### Turning it on

The review (`SkillsManagedPreview`) lists every folder rein does not manage:

| Kind | Meaning | Choices |
| --- | --- | --- |
| `new` | No registry skill has this name | Bring in (default), Move aside, Delete |
| `in_registry` | The registry has this exact version | Keep (default), Move aside, Delete |
| `conflict` | The registry has a different version under this name | Move aside (default), Delete |

For `in_registry`, `in_place` says whether Keep leaves the folder as it is or,
for a folder under another name or behind a link, installs rein's own copy and
sets this one aside. `clash` marks two new folders with one name and different
versions; bringing in both leaves a conflict to settle.

`SkillsSetManaged { enabled: true, choices }` takes one choice per folder.
Review ids cover the path and a digest of everything in the folder, so a folder
that changed after the review gets no choice and is set aside. Set-asides and
deletes run first, then imports (classified against the registry as each is
committed), then keeps, then the ordinary sweep. The mode is recorded only after
all of it succeeds; if anything fails it stays off and whatever was already set
aside is listed under Moved aside.

### While it is on

The daemon sweeps every 15 seconds, under the same lock as every other change
to the skill folders, and reads the mode under that lock:

- a folder that appears in a harness folder is set aside;
- a selected skill whose managed copy is missing is installed again;
- rein's own copy of a skill no harness on that folder selects is dropped
  (deleted only if rein can rebuild it).

Leftovers of an original that could not be fully removed are left in place and
flagged on the set-aside entry.

`SkillsDisabledAction` restores an entry (only while the mode is off), brings
it in (adds it to the registry and installs it; the original stays set aside
until deleted) or deletes it.

### Turning it off

Every set-aside folder goes back where it was. An entry stays listed when a
folder with the same name now exists, or when it was brought into rein.
Skills selected in rein stay installed as ordinary managed copies.

### Limits

- Only user roots are managed. Project folders (`.claude/skills`,
  `.agents/skills`, `.opencode/skills`) are left alone.
- Hidden folders such as Codex's `.system` are never moved, and only folders
  directly under the root are considered; a nested skill is not seen.
- OpenCode also reads Claude Code's skill folder, so a skill selected for
  Claude Code is visible to OpenCode. The harness menu shows this as "via
  Claude Code" on the OpenCode row (`SkillHarnessAvailability::also_reads`).
- Skills that come from a harness plugin live outside the user root and are not
  affected.

### Managed mode: follow-ups before it leaves Labs

From council review rounds 1 to 3. Unless marked, none of these applies while
the Labs switch is off.

- **Cross-filesystem last-moment races.** A move aside across filesystems
  compares the copy with a digest taken before copying, and a restore can race a
  folder recreated after its existence check. Restore should copy to a sibling
  temp folder and rename it into place; the move should re-check the source
  after copying.
- **Find Existing in managed mode** reports success for a linked or misnamed
  folder that the next sweep sets aside. It should install rein's copy and say
  the original was set aside, as the turn-on review does.
- **A selected skill whose `SKILL.md` was renamed** is no longer a skill folder
  to the scan, so it disappears while the inventory still says installed. The
  sweep should notice the marked folder and report or repair it.
- **An unreadable `SKILL.md` is offered as Bring in**, then set aside when the
  import cannot read it. Version-less entries should offer only Move aside and
  Delete.
- **The sweep hashes every file every 15 seconds**, and one unreadable file stops
  the whole sweep. Digests should be computed lazily (only for review and
  delete) and a per-entry failure should not stop the rest.
- **A review-time Bring in that is not adoptable** sets the original aside
  without marking it as brought in, so turning the mode off restores it beside
  rein's copy.
- **Relay and peer tasks** follow a later `reind login` too since ADR-090; the
  remote audit mirror still reads the session once at daemon start.
- **Junk files count as the user's.** A `.DS_Store` or editor backup inside a
  managed copy makes it "not rebuildable", so deselecting or updating that skill
  sets the folder aside instead of deleting it. Safe, but noisy; the rebuild
  check could ignore the same junk the bundle excludes. (Applies with Labs off
  too.)
- **A parked copy whose delete fails part-way** is renamed back, so what is left
  is where the harness reads it and the call reports the failure; if even the
  rename back fails, it stays in a `.rein-old-*` folder that only the error
  message names. The inventory reads the folder, so the skill shows as missing
  rather than installed. A later sweep or install should notice and clean up.
  (Applies with Labs off too; needs a permissions failure to happen.)

## Wire protocol

Requests are the `skills_*` family in `rein-protocol`:

- `SkillsList` returns the registry, per-harness install state and availability.
- `SkillsAdd`, `SkillsUpdate`, `SkillsRemove` mutate the registry and managed
  copies.
- `SkillsSetEnabled` toggles one harness on this machine.
- `SkillsImportPreview`, `SkillsImportCommit`, `SkillsConflicts` and
  `SkillsResolveConflict` implement import and conflict handling.
- `SkillsDiff` compares any two stored versions by path.
- `SkillsSyncNow` runs one push/pull cycle.
- `SkillsManagedPreview`, `SkillsSetManaged`, `SkillsSetManagedLabs` and
  `SkillsDisabledAction` implement managed mode.

Responses are `Skills`, `SkillAdded`, `SkillDetail`, `SkillsImportPreview`,
`SkillsManagedPreview`,
`SkillConflicts`, `SkillDiff` and `SkillSyncStatus`. `SkillsChanged` is a
transient event carrying the daemon's host id; `SyncStatus` is the transient
result of a background sync. Neither is written to the thread journal: a client
re-lists skills after `SkillsChanged`, and the registry itself is the durable
state.

The TypeScript bindings are generated from the Rust types by
`cargo test -p rein-protocol --test bindings`; do not hand-edit
`apps/ui/src/gen`.

## Testing

Hermetic unit tests cover frontmatter parsing, hash stability across directory
layouts, marker exclusion, path traversal, all four installers in temporary
homes, user-owned refusal, shared-root uninstall, import duplicates and
conflicts, diffing, the secret scanner and sync vector behaviour.

Two integration tests are ignored by default:

```text
cargo test -p rein-skills --test claude_pickup -- --ignored --nocapture
./scripts/test-connect.sh
```

The first installs a uniquely named skill and proves real Claude Code resolves
it in a temporary config directory. The second starts Postgres in Docker and
runs two registries through the real connect router, including a concurrent
edit and a rejected mismatched hash. `scripts/test-connect.sh` always tears the
compose project down, including on failure.

## Unverified or intentionally deferred

- Automated pickup tests exist only for Claude Code. Codex, OpenCode and
  Antigravity layouts come from inspecting the installed CLIs and their
  discovery rules; run a real pickup check before claiming parity on a new
  version.
- Project-scope installs are recorded but not performed.
- Git sources require a local `git` binary and network access; there is no
  bundled git implementation.
- Conflict resolution is local to one machine. The next sync publishes the
  resolved version through the normal vector rules.
