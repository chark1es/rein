# Skills

A skill is a directory with a `SKILL.md` entry point plus any references,
scripts and assets the model should read. rein keeps one registry per user,
places each skill so every harness it is on for loads it exactly once, and
syncs the same content-addressed versions between machines through
`rein-connect`, by itself. The design is recorded in
[ADR-034](decisions.md#adr-034-skills-are-content-addressed-bundles-installed-as-marked-copies),
[ADR-035](decisions.md#adr-035-connect-is-a-sync-mailbox-the-registry-decides-causality),
[ADR-130](decisions.md#adr-130-one-switch-per-skill-placed-once-per-harness-next-to-npx-skills)
and [ADR-135](decisions.md#adr-135-skills-sync-reaches-every-machine-within-seconds-onoff-included-behind-one-account-switch).

## Change several skills at once

Open **Settings → Tools → Skills**. Type part of a name or description in
**Filter skills** to narrow the list. On a phone, tap **Select**.

- Check the skills you want. On desktop, Shift-click another checkbox to
  select a range. On a phone, you can also tap the row.
- The checkbox above the list selects every matching skill, including those
  below the screen. A dash means only some are selected. Check it again when
  all are selected to clear the checks.
- Choose **Enable** or **Disable** to change every harness for the selected
  skills. To change one harness, open the skill's details instead.
- **Delete** shows the count and up to five names before you confirm. It
  follows the same [removal rules](#how-removal-works) as removing one skill.

Each action runs on the connected computer. If you have
[account sync](#sync-through-connect) on, the changes reach your other
computers too. If some changes fail, rein names each skill and gives the
reason. Only failed skills stay selected so you can try again. You can leave
Skills while the changes run. When you return to that computer, rein still
shows any failures and selects those skills for you.

Use **Clear selection** or press Escape to start over. Changing the filter
also clears the selection. Each computer keeps its own failure report.

## The bundle model

`SKILL.md` must exist. Its flat YAML frontmatter supplies `name` and
`description`; when `name` is absent the directory name is used. Everything in
the directory is part of the bundle except:

- `.rein-managed`, the ownership marker older versions wrote;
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

All four supported harnesses read a native `SKILL.md` directory. A harness can
read more than one user folder; "exactly once" counts every one of them. The
table is the contract `install::detect_layouts` implements; it is returned to
the UI as `SkillHarnessAvailability` (`reads` lists every folder, its own
first).

| Harness | Its own user folder | Also reads | Project scope | Verified |
| --- | --- | --- | --- | --- |
| Claude Code | `~/.claude/skills` | nothing | `.claude/skills` | Yes, 2.1.323: a copy was installed and `/skill-name` resolved in a real session |
| Codex | `$CODEX_HOME/skills` (default `~/.codex/skills`) | `~/.agents/skills` | `.agents/skills` | `codex-cli 0.174.0`: both roots are named in the binary (`codex-home-skills`, `user-agent-skills`). Not exercised by an automated pickup test |
| OpenCode | `$XDG_CONFIG_HOME/opencode/skills` (default `~/.config/opencode/skills`) | `~/.claude/skills`, `~/.agents/skills` | `.opencode/skills` | `opencode v2.4.5`: assumed from its documentation and the skills CLI 1.10.1 agent table (OpenCode reads the shared folder globally); the binary was not conclusive. Not exercised by an automated pickup test |
| Antigravity | `~/.gemini/config/skills` | `~/.agents/skills` | `.agents/skills` | `agy 1.5.20`: its changelog (in the binary) adds `~/.agents/skills`, with `~/.gemini` winning a name clash. The skills CLI 1.10.1 still links into `~/.gemini/config/skills` for it. Not exercised by an automated pickup test |

`~/.agents/skills` is the **shared folder**: the skills CLI (skills.sh,
`npx skills add`) keeps its real copy of each skill there and records the
source in `~/.agents/.skill-lock.json` (`$XDG_STATE_HOME/skills/.skill-lock.json`
when that is set).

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

## Placing a skill: one switch

Each skill has one switch. **On** means every harness detected on the computer
loads it exactly once; **off** means none does. The details dialog keeps a
check per harness for the rare case of wanting a skill in only some harnesses
(`SkillsSetEnabled`); the switch is `SkillsSetOn`. Both choices sync: turning a
skill off on one computer turns it off on your others (see
[On and off on every computer](#on-and-off-on-every-computer)).

Where the files go is decided per skill by `placement::plan`, a pure function
over the slot `<root>/<skill>` of every root:

- The shared folder is preferred: one folder serves Codex, OpenCode and
  Antigravity. A folder the skills CLI already put there is reused, never
  copied.
- Claude Code (which does not read the shared folder) gets a **link** to it,
  made like the skills CLI makes it (`../../.agents/skills/<name>` on Unix, an
  absolute directory link on Windows). Without links (Windows without Developer
  Mode) it gets a **copy**, and then OpenCode would see two folders, so rein
  uses each harness's own folder instead of the shared one; the details dialog
  says a copy was used.
- A link to the shared folder and the shared folder itself are one folder:
  OpenCode reading both is not a duplicate.
- Off removes only what rein placed. Someone else's folder (the skills CLI's,
  or the person's) is **set aside**, restorably, only to hide the skill from a
  harness it is off for, and turning the skill on puts it back. Off, on, off,
  on round-trips for every kind of folder without an error or a lost byte. If
  a new folder took the old one's place meanwhile, the set-aside original is
  listed under **Moved aside** instead (restore it once the place is free, or
  delete it) and the app says so (`SkillFolderKept`); it is never left hidden.
- OpenCode reads Claude Code's folder, so a skill on for Claude Code is visible
  to OpenCode even when OpenCode is off; the dialog says so.

A skill that is in a folder under another name (`my-review/` declaring
`name: review`) counts as seen; rein does not place a second copy beside it.

### Ownership

rein records what it placed in the registry (`skill_placements`: path, copy or
link, and the version of a copy) instead of writing `.rein-managed` into the
folder. A marker inside a folder another tool rewrites (`npx skills update`
replaces the shared folder) was lost, and an older rein wrote one *through* the
Claude Code link into the skills CLI's folder. On startup and on every scan:

- a copy with an old marker becomes a recorded placement;
- a marker in the shared folder is removed (it was written through a link and
  the folder is not rein's);
- a skill with no on/off rows on this computer starts as your synced on/off
  choice says, when you made one; otherwise on for the harnesses that already
  see it (a skill pulled from another computer starts on everywhere);
- rein's extra copies that duplicate the shared folder for the same harness are
  removed (deleted when rein can rebuild them, set aside otherwise).

### Picking up changes on disk

The daemon watches every folder a detected harness reads and scans them about
a second after something in one changes (a burst of writes, like `git pull` or
`npx skills update`, is one scan). It also scans every 30 seconds, for anything
a watch misses: a folder created later, a skill linked from elsewhere (links
are not followed), a filesystem without change events. A scan does this:

- a skill folder rein does not know (someone ran `npx skills add` in a
  terminal) joins the registry, on for the harnesses that see it, with the
  skills CLI's lock entry as its source;
- a folder rein tracks that holds a version the registry never had
  (`npx skills update`, a hand edit) becomes the new registry version, rein's
  other copies are rewritten, and sync pushes it. Several folders changed in
  different ways are left for the person (they show as duplicates). A folder
  holding a version the registry *had* is stale, not an edit.

While `npx skills add` is running from the Add dialog the scan waits, so it
never imports a half-written folder, and an add waits for a scan that was
already running. Adding the same package again turns its skill on, and a newer
version the CLI just wrote updates it; a skill of the same name from anywhere
else stays a conflict.

Only the production daemon (`reind serve`) manages the person's own folders.
Any other daemon, every test included, gets a sandbox home under its data
directory (`<data_dir>/skills/home`) with `$CODEX_HOME` and the other
overrides ignored, so it never reads or moves a real skill folder
(`DaemonBuilder::with_skills_home`).

The scan writes to a folder rein did not make only to:

- set it aside for a harness the skill is off for;
- remove the `.rein-managed` marker an older rein wrote into the shared folder
  through a link;
- bring it up to a newer registry version when nobody changed it here (see
  [Folders that get the synced version](#folders-that-get-the-synced-version)).

The **Find existing** review is still there for folders under another name and
for conflicts; plain new skills no longer need it.

### Duplicates

A duplicate is a skill name a detected harness loads from two or more real
folders, same version or not (`SkillInventory::duplicates`). The page shows one
card per name, with every folder, who put it there and its version; the
skills CLI's folder is recommended, then the newest. **Keep** (`SkillsResolveDuplicate`)
keeps the chosen folder: every other folder with that name is deleted when
rein placed it and can rebuild it, and set aside otherwise; a kept folder with
another version becomes the registry version. rein never resolves a duplicate
of someone else's folders on its own. Registry skills whose files are the same
under different names are listed too (`twins`).

### How removal works

Removing a skill turns it off everywhere (rein's copies and links go, anyone
else's folder is set aside and listed under Moved aside, so it is not imported
again by the next scan), then tombstones the registry row; sync carries the
tombstone. Updating a skill rewrites rein's copies, and someone else's folder
only when nobody changed it here (see
[Folders that get the synced version](#folders-that-get-the-synced-version)). The removal rule below
("How rein removes files") applies to all of it.

## Sources

`SkillsAdd` and `SkillsUpdate` accept one of:

- `local_folder`: a directory on the daemon host; the absolute path is recorded.
- `git`: a URL, a commit and an optional subdirectory. The daemon clones with
  `--no-checkout`, checks out the exact commit, resolves the full id and refuses
  a moving branch. The resolved commit is recorded with the version.
- `harness_dir`: a directory owned by a harness, recorded together with that
  harness.
- `connect`: applied by sync, not accepted as a manual source.
- `skills_sh`: a skill installed by the skills CLI, recorded from its lock
  file (package, skill, `skillPath`).

### Adding from skills.sh

`SkillsAddPackage { package, skills }` installs with the real skills CLI, so a
skill added from rein is laid out (and later updated by `npx skills update`)
exactly like one added in a terminal. The daemon runs, with an argument list
and never a shell,

```text
npx --yes skills@1 add <package> --global --yes --json --skill <names…> --agent <detected harnesses…>
```

(`npx.cmd` on Windows) in a scratch folder under the data directory, with
`HOME`/`USERPROFILE` set to the home rein reads, telemetry off and a
180-second limit. The package must be `owner/repo` or an `https://` URL and the
skill names plain names; both are validated before they become arguments. The
`--json` result names the folders written; rein reads them and adds them with
their lock-file source. `SkillsListPackage` runs `skills add <package> --list`
for the dialog's optional "List skills" step.

Without Node.js, rein clones the repository's default branch itself, finds
`skills/<name>/SKILL.md`, `<name>/SKILL.md` or any `SKILL.md` declaring the
name, and adds it as a `git` source pinned to the cloned commit. Both requests
are answered from their own task, so the socket keeps serving while they run.

The Add dialog takes `owner/repo`, `owner/repo@skill`, a GitHub link (one to a
single skill under `skills/` picks it) or a whole command copied from skills.sh
(`npx`, `bunx`, `pnpm dlx`, `yarn dlx`); `skillsSh.ts` reads it and shows what
will be installed.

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

Skills sync between every computer signed in to your rein-connect account,
by themselves. Adding, changing, removing or switching a skill on one
computer does the same on the others, usually within two seconds when both
are online.

### The switch

**Settings → Account → Sync skills and MCP servers** turns it on or off for
the whole account (ADR-135). It is on by default. It is stored on rein-connect
(`users.library_sync`), with a revision that grows every time it is written
(`users.library_sync_revision`), so every computer, the phone and the web app
read the same value (`GET /v1/me` → `library_sync`, `library_sync_revision`).
It has its own endpoint, `PUT /v1/me/library-sync`, which writes that one
column, moves the revision on, and answers with what it stored and the new
revision; no other account setting is ever sent with it. A relay that has the
switch includes `library_sync` in `/v1/me`; one from before it leaves it out
and always syncs. The app offers the switch only when the relay has it (until
then Settings says it needs the rein-connect update) and counts a change only
when the relay answers with the stored value. Flips go out one at a time, in
order, and belong to the account they were made in: after a sign-out or a
sign-in to another account, a flip still waiting is dropped, never sent to the
new account. A refresh decides what it shows of the switch when it paints (not
when `/v1/me` answered), and never puts back an older value: not while a flip
is waiting or after one started or finished during the refresh, and not with a
revision older than one the app already saw.

While it is off, nothing more is sent, and rein-connect, not a notice, decides
that. Every sync reads the switch once (`GET /v1/me/library-sync`), after the
folder lock and all of the preparing, and runs at the revision it read; off, it
sends nothing. On, the push goes out at once carrying that revision
(`x-rein-library-sync-revision`). rein-connect refuses a push whose revision is
not the current one before reading its body (`library_sync_off`), and every
write a push makes checks the switch again in its own transaction, so nothing
is stored after the switch is off: not a new version, not an on/off choice, and
not a conflict (an entry's conflict is recorded in the same transaction as its
content). The only bytes that can still leave a
computer after the switch went off belong to a push whose read answered on just
before: at most one request, sent within one round trip, refused unread. This
holds even when the computer missed the notice (its relay socket was down).

Pulls follow the same revision. rein-connect reads the switch, the entries
and the open conflicts in one transaction (holding the switch still until the
whole answer is read), refuses while it is off, and names in every answer the
revision it was served under. A computer applies an answer only if it was
served at exactly the revision its sync read; otherwise it applies nothing,
keeps its cursor, and ends as the switch now is: off shows off, on again syncs
again at once. A push in that same sync was stored, so it counts as sent,
however the pull stopped (an answer from another revision, an off notice, the
pull refused as off, the network), and turning sync back on does not send it
again. So
nothing rein-connect read after the switch went off is ever applied, notice or
not. One thing it cannot take back: an answer served while the switch was
still on, when the off lands after it and no notice reaches the computer in
time, is applied; that computer shows off at its next sync.

Skill sync belongs to one rein-connect session: one sign-in of this computer
to one account. Signing in again, even to the same account, is a new session;
a token refresh is not. Three rules keep sessions apart:

1. **A sync belongs to one session, start to finish.** Every request a sync
   makes (reading the switch, pushing, pulling) goes out as the session the
   sync started with, with its token, to its rein-connect. If that session
   ends or changes while the sync runs, the next request is not sent (not
   even a token refresh or a retry after the token was refused), the sync
   stops, and an answer that still arrives is not applied.
2. **Changing accounts starts skill sync over.** Signing out, signing into
   another account, or signing in again, stops the sync loop, waits for a sync still running to stop, and
   forgets everything kept for the old session: the pull cursor, what was
   sent, what the relay stores, and the switch and its revision. Signed in
   again, the computer syncs from the beginning at once: everything it has is
   sent, and everything the account has is pulled. The skills on the computer
   stay; they are not per account.
3. **An update starts over once.** Sync bookkeeping from a daemon before this
   version names no session, so it is cleared on the first run instead of
   being given to whichever account is signed in. Every computer pulls
   everything once after the update, on/off choices included.

The notice that the switch moved carries its value and revision, and stops a
sync early; a notice older than what a computer already knows (notices can
overtake each other) changes nothing. A pull that was out when a notice moved
the switch is not applied, and the sync ends saying sync is off rather than
"Synced"; the off notice shows on the Skills page at once, even while a sync
is still running. rein-connect also refuses pulls while the switch is off, tells no
computer anything, and each Skills page says sync is off with a link to the
switch. What each computer already has stays as it is. Turning it on syncs
every computer at once. MCP server sync uses the same switch.

### How a change travels

1. **On the computer where it happens.** A change made in rein, a skill added
   with `npx skills add`, a hand edit or `npx skills update` changes the
   registry (folder changes are noticed by the watch, see
   [Picking up changes on disk](#picking-up-changes-on-disk)). About two seconds
   later (a burst of changes is one sync, and two syncs never run at once) the
   daemon pushes.
2. **On rein-connect.** When the push writes something, connect sends
   `sync_changed` (`{ kind: "skills", seq }`) over the relay socket each
   daemon already holds, to the account's other daemons only: not the one that
   pushed, not apps, not a computer whose host is switched off.
3. **On the other computers.** The daemon pulls at once, places what it
   pulled and publishes its status, so the Skills page says "Synced just now".
   A notice for a change it already has pulls nothing; notices that arrive
   during a sync become one more sync after it.

Each daemon also syncs every five minutes and right after it signs in, so a
missed notice (or an older relay that sends none) still arrives. Signed out it
waits; offline it retries after 30 seconds, doubling up to 10 minutes. A push is
sent only when the registry (content or on/off) changed since the last
successful push; otherwise the sync only pulls, without reading any bundle.

### What is stored, and causality

The daemon is the authority; `rein-connect` is a per-user mailbox. A push sends
every local entry (including tombstones) with a version vector keyed by the
registry's stable machine id. The vector's clock is the registry's monotonic
revision, so two machines cannot reuse the same counter.

The relay validates that every payload reconstructs its manifest and hashes to
the advertised version. It then stores the bundle envelope-encrypted with the
connect KEK and an AAD binding `user_id`, `skill_id` and `version`, and opens it
again to answer a pull: the encryption protects a database dump, and the relay
itself can read skill contents. Name, description, version, vector, ETag and
the on/off choice stay plaintext so causality can be compared without
decrypting content.

Causality rules for content:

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

### On and off on every computer

Each entry carries the skill's on/off choice when someone has made one
(`SkillEnablement`): which harnesses it is on for, by harness (`claude-code`,
`codex`, `opencode`, `antigravity`), not by computer, each with when it was
made. Only your switches write it, and only what you switched: turning a skill
on or off writes every harness; turning one harness writes that harness alone,
even the first time. What rein decides by itself (a skill found in a folder
starts on for the harnesses that already see it, a newly installed harness
starts as it sees the skill, a harness this computer lacks reads as off here)
stays on that computer.

- For each harness the latest choice wins, whichever computer made it. Two
  computers that switch different harnesses of one skill at the same time both
  keep their change; rein-connect merges them harness by harness. On a tie
  (the same microsecond) rein-connect's choice wins, the way content does, so
  every computer ends up the same. It is decided apart from the content, so
  switching a skill never makes a new version or a conflict.
- A computer applies a choice to the harnesses it has. A harness it does not
  have is remembered and followed if it is installed later. That includes a
  harness that comes back: rein remembers which harnesses it found last time
  (`detected_harnesses`), and one that was gone and is back takes the choices
  made meanwhile instead of keeping its old rows. A harness the choice does not
  name keeps that computer's own default.
- A skill that arrives on a computer for the first time starts as the choice
  says: a skill you turned off is not placed anywhere there.
- rein-connect keeps the choice beside the entry (`enablement_json`, every
  harness with its time; `enablement_at`, the latest). A push from an older rein, which does not know about it,
  leaves it as it is; an older rein pulling ignores it.
- A relay that stores choices says so in every push and pull answer
  (`enablement`). Choices pushed to an older relay, which drops them, are not
  marked sent: the daemon records only their content as sent, sends content
  changes only while that relay answers (so it does not resend every bundle),
  and once a relay that stores choices answers, the next sync sends them.

### Folders that get the synced version

rein places its own copies and links, and rewrites them when the version
changes. A skill can also live in a folder rein did not make: the skills CLI's
folder in `~/.agents/skills`, or one you made. Such a folder gets the synced
version too, when nobody changed it here:

- rein remembers the version it last saw in each such folder while the folder
  matched the registry (`skill_folder_seen`);
- when the registry moves on (another computer's version arrives, or you
  update the skill in rein) and the folder still holds exactly that version,
  its files and nothing else, rein rewrites it in place, the way it rewrites
  its own copies;
- a folder you changed here becomes the new version instead (as any edit
  does), and a folder that holds anything more (a `.git`, an extra file), a
  link, or a folder rein never saw match is left as it is.

rein still never removes or moves someone else's folder except to hide a skill
that is off. This is separate from **Manage skill folders with rein** (Labs),
which decides which folders rein moves aside.

### Secret scanning

Before the first byte leaves the machine the daemon scans the exact bytes that
would be pushed. It matches PEM private keys, AWS access key ids, GitHub, Slack,
Stripe and provider API keys, JWTs and generic credential assignments. A
finding keeps that one skill on this computer; every other skill still pushes,
and everything from your other computers still arrives. The status is
`Blocked` with the last sync time, the skill's name and the file and line to
fix ("Synced just now. deploy-notes stays on this computer: Remove the secret
(SKILL.md:6 …)"). Fix the skill or remove it from the registry and it syncs on
the next change.

### Status, signed out and offline

The page shows one status line ("Synced 2 minutes ago", "Waiting for the first
sync", the signed-out explanation, "Sync is off for your account", a skill held
back) and no button. A sync does not hold the skill folders while it talks to
the relay, so the switch never waits on the network; only placing what was
pulled takes them. A change made while a sync is out is pushed by the next one.

A sync runs in three steps: under the folder lock it takes one snapshot of the
registry (exactly what it pushes); without any lock it pushes and pulls; under
the lock again it records rejected pushes, applies what it pulled (content and
on/off) and places it. What it records as pushed is what the relay now holds,
with content and on/off tracked apart: for each skill, content the pull
replaced as it was right after the pull (before placing), an on/off choice as
it is when it now matches rein-connect's exactly, every other part as the
snapshot had it. So a switch made during a content pull, an edit made during an
on/off pull, or a hand edit that placing a pull picked up still goes out, and
an entry that brings only an on/off choice is no content conflict. After each
sync the daemon compares the registry with what it recorded as sent; when they
differ, it starts the next sync at once instead of waiting for the five-minute
timer. A daemon that did not know on/off pulled past those choices; the
update clears its cursor (rule 3 above), so they are read. A registry update is a compare-and-set on the revision its caller read,
and a pulled version for a skill that changed here during the sync is kept as a
conflict, so neither side is lost. `SkillsSyncNow` stays in the protocol for
older clients.

`SkillsSyncNow` always returns a status. Skill sync runs under the **daemon's**
rein-connect session, which signing in on that computer's desktop app creates
(ADR-096), as `reind login --connect <url>` does; signing in on a phone or in a
browser does not sign any daemon in. With no session the
state is `SignedOut`; when connect cannot be reached it is `Offline`; with the
account switch off it is `Off`. Registry and installed copies still work
locally in every case.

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
  Claude Code is visible to OpenCode (`SkillHarnessAvailability::reads`).
- The shared `~/.agents/skills` folder is not swept; skills appearing there
  are not imported on their own while managed mode is on. A link into the
  shared folder for a registry skill counts as rein's.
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
- `SkillsSetOn` turns one skill on or off on this machine; `SkillsSetEnabled`
  toggles one harness.
- `SkillsResolveDuplicate` keeps one folder of a duplicated skill.
- `SkillsListPackage` and `SkillsAddPackage` list and install a skills.sh
  package (answered with `SkillsPackage` and `SkillsPackageAdded`).
- `SkillsImportPreview`, `SkillsImportCommit`, `SkillsConflicts` and
  `SkillsResolveConflict` implement import and conflict handling.
- `SkillsDiff` compares any two stored versions by path.
- `SkillsSyncNow` runs one push/pull cycle (the app no longer sends it).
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
layouts, marker exclusion, path traversal, the placement planner (every folder
kind, with and without links), import duplicates and conflicts, diffing, the
secret scanner and sync vector behaviour. `reconcile::tests` runs the cases
from a real machine in temporary homes with real links: an `npx skills` install
imported on its own and turned off and on (as a whole and for Claude Code
alone), a plain folder and a shared-folder-only install round-tripped byte for
byte, the old layout (a marker through the link, three extra copies) folded
after `npx skills update`, a link-imported skill with no install rows, a hand
edit picked up as a new version, a duplicate resolved, twins, copies without
links, `SkillsAddPackage` against a stand-in `npx` that records its arguments,
and a burst of changes synced once.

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
