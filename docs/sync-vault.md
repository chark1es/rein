# The vault: end-to-end-encrypted sync of memory, projects and instructions

The vault is how memory notes, project records and instruction layers sync between the
computers of one rein account (ADR-248, ADR-249). rein-connect carries them as ciphertext under a
key it never holds, and orders writes per record. This page describes the key, the relay and the
daemon's sync task. It runs behind Settings → Labs → **Sync memory and instructions (end-to-end
encrypted)**, the account's switch, off by default.

## What the relay sees

Each record is sealed with XChaCha20-Poly1305 under the **account vault key** (AVK). The relay
stores, per record:

| Field | What it is |
|---|---|
| `kind` | `memory`, `project` or `prompt`. There is no tombstone kind. |
| `rid` | 22 base64url characters of `HMAC-SHA256(K_idx, kind ‖ 0x00 ‖ logical id)`. Opaque: the relay cannot tell which note or project it is. |
| `rev`, `seq` | The record's revision (1, 2, …) and its place in the account's write order. |
| `edit_id` | A UUID per edit, so a push sent again gets the same answer. |
| `epoch` | Which AVK epoch sealed it. |
| `author_device` | The daemon that pushed it (rein-connect checks it is the pusher). |
| `deleted` | Whether the record is a delete. |
| `nonce`, `ciphertext` | The sealed payload, padded to a multiple of 256 bytes. |

So the relay learns kinds, record counts, padded sizes, timing and which computer wrote what. It
never sees titles, bodies, scopes, project ids, remotes or roots. Phones and the web app never
hold the AVK; they read memory through a daemon.

## The account vault key

- **Per epoch:** 32 random bytes and a 16-byte random key id. HKDF-SHA256 with the key id as salt
  derives `K_rec` (info `"rein vault record v1"`, seals records) and `K_idx` (info
  `"rein vault index v1"`, makes record ids). Record ids always use **epoch 1**'s `K_idx`, so a
  note keeps its id across rotations.
- **Associated data:** `"rein-vault-rec-v1" ‖ user ‖ kind ‖ rid ‖ (base_rev+1) ‖ base_rev ‖ edit_id ‖
  epoch ‖ author_device ‖ deleted`, each field length-prefixed. A relay that moves a record to
  another rid, revision, author or delete flag hands the daemon a record that does not open.
- **Padding:** the plaintext gets `0x80` and zeros up to the next multiple of 256 bytes; at most
  16 KiB padded.
- **Genesis:** a daemon makes a candidate key, keeps it as pending, and claims it with
  `POST /v1/vault/genesis {key_id}`. The relay stores the first key id per account under the
  account's lock. A claim *wins* exactly when the claimed epoch holds its key id, however many
  epochs came since, so a retry after a lost answer keeps the key the account depends on; the
  answer also names the current epoch. The loser discards its candidate before sealing anything
  and waits for a wrap. Pending candidates are kept one per epoch, so a rotation never overwrites
  an unresolved genesis.
- **Rotation:** `POST /v1/vault/epoch {from, to, key_id}` succeeds only while `from` is the current
  epoch, so of two daemons rotating at once (after a revoke, say) one wins. New writes use the new
  epoch, and the relay refuses a record sealed under an older one (`old_epoch`, not recorded, so
  the same edit goes in once sealed again). Nothing is re-encrypted: a revoked computer already
  saw the old records.
- **Distribution:** each epoch's key travels from daemon to daemon as a *wrap*, `rein-mcp`'s
  authenticated X25519 seal with info `"rein vault key wrap v1"` and associated data
  `"rein-vault-wrap-v1" ‖ user ‖ epoch ‖ key_id ‖ sender ‖ recipient`. A daemon wraps only for a
  computer its person confirmed (the ADR-136 fingerprint comparison), to the key they compared,
  and opens a wrap only from a computer its person confirmed. A device the relay lists but nobody
  confirmed never gets a key and cannot give one.
- **Storage:** every key sits in one `0600` file sealed with XChaCha20-Poly1305 under a 32-byte
  file key. The file key is in the OS keychain (service `rein-vault`, account = the vault's relay
  and user), or in a `0600` encrypted sibling file on hosts without a credential store. Only those
  32 bytes reach the keychain, so Windows' 2,560-byte credential limit never caps the epochs kept.
  A keychain read error is an error, never "no keys". Every change is a locked
  read-modify-write. Every epoch is kept, so old records still open, until the relay's epoch list
  shows it was replaced (a lost claim, or a reset: a new epoch 1, or no epoch at all while keys are
  held). Even then a key is only *retired* (up to 32 kept), never deleted, so a wrong listing
  destroys nothing, and a retired key the relay lists again is held again. A pending candidate the
  relay lists as its epoch's key won its claim (the answer was lost) and is held.
- **Recovery:** no recovery code. Every daemon holds a full replica. If no computer holds epoch 1
  any more, nothing can be sealed again (record ids need epoch 1), and a person resets the vault
  (below); the daemons claim a new genesis and seed again.

## Relay routes

All need a signed-in, approved daemon, except the switch.

| Route | What it does |
|---|---|
| `GET`/`PUT /v1/vault/switch` | The account's vault switch (`users.vault_sync`), off by default. Only an app a person signed in to may turn it; every daemon hears `SyncChanged{kind: vault}` with the new revision. |
| `POST /v1/vault/genesis` | Claim epoch 1 (above). |
| `POST /v1/vault/epoch` | Claim the next epoch (above). |
| `GET /v1/vault/wraps` | Every epoch, the wraps addressed to the caller (sealed to its current key by a computer with its current key), which other daemons lack a wrap **from the caller** of which epochs (per sender: a wrap from a computer the recipient does not trust gives it nothing), and `rekey_from` while a revoke's rotation is owed. |
| `PUT /v1/vault/wraps` | Store wraps. One for an unknown epoch, for a recipient that is not an approved daemon of the account, for the pusher itself, or naming keys either computer no longer has, is dropped. |
| `POST /v1/vault/push` | Up to 256 records, 4 MiB of ciphertext. Carries `x-rein-vault-sync-revision`, the switch revision the daemon read as on. The edit id and the author device are bound into each record's associated data and served back as Postgres spells UUIDs, so only that spelling (lowercase, hyphenated) is accepted. |
| `POST /v1/vault/pull` | `{after_seq, limit ≤ 500}` → `{records, next_seq, has_more, switch_revision, epoch}`. |
| `POST /v1/vault/reset` | `{"confirm": "RESET"}`, from an app a person signed in to only. Forgets every key epoch, wrap, record and edit decision of the account on the relay, keeps the write sequence (a cursor never meets a reused sequence), moves the switch revision on (a push prepared before is refused) and tells every daemon. Each daemon keeps its replica, sees a new epoch-1 key id, detaches and seeds again (ADR-249). |

Push and pull run only while the switch is on (`403 vault_sync_off` otherwise, also when a push's
revision is not the current one). Key management does not need it, so a rotation after a revoke
is never held back.

### Push: compare-and-swap per record

The whole push is one transaction under `pg_advisory_xact_lock("rein-connect vault <user>")`. For
each record, in order:

1. An edit accepted before on the same base gets the same answer again (`vault_edits`, kept 30
   days, at most 500,000 per account: `edit_limit` past that).
2. If the stored revision equals `base_rev` (or the record is new and `base_rev` is 0), the record
   is accepted as `rev = base_rev + 1` at the next sequence. Otherwise the answer is
   `stale {stored_rev}`: the daemon pulls, merges and pushes again on the new base, and may reuse
   the edit id for the merged record. A stale answer is not recorded: revisions only grow, so the
   same edit stays stale on its own.
3. Other refusals are not recorded either, so the same edit can go in later: `old_epoch`,
   `live_limit` (50,000 live records per account), `deleted_limit` (250,000 deleted records) and
   `edit_limit`.

A delete is the same record (same rid) with `deleted: true`, pushed on the last synced revision.
So a delete and an edit of one note compete for one slot: whichever comes second is stale and
goes through the merge. The relay keeps deleted records; they are the synced tombstones, and
count toward their own limit, not the live one.

Other limits: a record's ciphertext must be a whole number of 256-byte blocks plus the 16-byte
tag, at most 16 KiB padded (a delete at most 1 KiB: it names what it deleted, never the note);
120 pushes per daemon per minute (`429`). After an accepted push the
account's other daemons get `SyncChanged{kind: vault, seq}`.

### Pull: paged, in order

A pull reads the switch and the account's clock first, then records with
`after_seq < seq ≤ clock`, oldest first. A push that commits during the pull has a higher
sequence and comes with the next one, so the cursor never skips a record. A record overwritten
since it was pulled appears again at its new sequence. `next_seq` is the last record's sequence
while more wait, else the clock.

### Revocation

Revoking a device (`DELETE /v1/devices/{id}`) deletes every wrap sealed to or by it in the same
transaction as the MCP packet delete, and, for a daemon, records `vault_clock.rekey_from` = the
current epoch. Until the account moves past it, every write sealed under an epoch up to it is
refused as `old_epoch`, and the wraps listing carries `rekey_from`. The record is durable, so the
rotation happens even when no other daemon was running to see the computer go: the next daemon to
run claims the next epoch (the first to win wraps the new key to the computers its person trusts)
and the claim clears it. A record's author is kept as sent (no foreign key), so a revoked device's
row deleted by the 30-day sweep never makes the records it wrote unreadable.

## Failure modes this design answers

- A malicious relay reads or forges a record: it has no key, and the associated data binds the
  slot, revision, edit and author (F2).
- A relay plants a phantom device or key: wraps follow mutual fingerprint trust; genesis is a
  compare-and-swap (F3).
- Two daemons create the key or rotate at once: one claim wins, the loser discards before sealing
  (F5).
- A revoked device: its wraps go in the revoke transaction, new writes use a new epoch, and what
  it already saw cannot be recalled (F6).
- Withholding or rolling back records is possible for a relay; daemons never apply a revision at
  or below one they hold, and their cursor never goes back (ADR-249).
- Epoch 1's only holder is lost: a person resets the vault and the daemons start over from their
  replicas.

## The daemon (ADR-249)

`crates/rein-daemon/src/vault/` runs one sync task per daemon; `crates/rein-memory/src/vault.rs`
keeps its state in `memory.db` (migration `0007_vault.sql`).

### What syncs

| Kind | Logical id | Payload | Never synced |
|---|---|---|---|
| `memory` | the note id | the frozen record v1 (`vault_codec.rs`, golden-tested): id, scope, `git:` project, kind, title, body, sorted tags, status, pinned, origin (person, agent, outside), accepted, superseded by, conflicts with, valid to, source (harness, model, device; no thread id), created, updated and last-used times, content hash | `local_only` notes, legacy thread notes, `path:` projects, proposals (this computer's review items), anchors, search text, counters, injections, revisions, evidence, the missing-file flag |
| `memory`, deleted | the note id | `{id, content_hash, scope, project_id, deleted_by}` | the note itself |
| `project` | the project id | roots, remotes, display name, `merged_into`, `split_by_remote`, created and updated times | `path:` projects, bindings, hints, the per-computer project rows |
| `prompt` | `prompt:global`, `prompt:project:<git:…>` | body, `inherit_global`, updated time | `local_only` layers, layers of `path:` projects, drafts, history, snapshots |

The encoders refuse every never-synced class, so a bug elsewhere cannot seal one. Memory settings
are not synced (ADR-159's fan-out as before).

### Outbox and seeding

Triggers in `0007_vault.sql` enqueue a row in `vault_outbox(kind, logical_id, gen)` in the same
transaction as every change of a note, layer or project record: inserts, updates of a synced field,
a hard delete (the delete trigger keeps the note's sync state, and the tombstone trigger moves it
onto the tombstone, DL-59), a conflict link (WP01 writes both sides without a revision bump; both
enqueue), a registry revision bump, and a row becoming syncable (`local_only` cleared, a note moved
onto a `git:` project, a fork split). A synced note that stops syncing (made `local_only`, moved
onto a `path:` project) is enqueued too (`0008_vault_unsync.sql`): its push is a delete on the
synced revision, so the other computers drop it, and once that is acked the row here is `local`
and sends nothing more; pulled records for it only move its revision. A crash between a write and its push loses nothing. The
outbox is keyed by logical id because a computer without the key cannot compute record ids yet;
the base revision is read from the row when it is pushed.

**Seeding** enqueues, in one transaction, every row that syncs and is not synced for the account
(`sync_state` not `synced` or `quarantined`): notes, their synced deletes, layers and project
records. It runs when the vault is first attached to an account, when memory is turned on (notes
skipped while it was off are pulled again from the start), after "Copy my memory into this
account", and after a vault reset. It is idempotent; a never-synced row goes as a create
(`base_rev 0`), and a create of a record the relay already holds comes back stale and merges.

### A round

1. Read the account's switch (`GET /v1/vault/switch`); off ends the round. A pull answered under
   another switch revision, or a refused push, ends it too.
2. Attach `memory.db` to the signed-in `(relay, user)`. The first account seeds every eligible
   row. **Another account detaches every row**: rows keep the account they belonged to and are
   never pushed to the new one, until the person chooses "Copy my memory into this account"
   (Settings → Sync), which makes them never-synced rows of the new account and seeds them.
   Nothing waiting is dropped: a change of a row another account owns (made before the switch, or
   after it) is **parked** under that account in `vault_parked` and goes back into the outbox when
   that account is signed in again; its rows not synced yet are seeded and its records pulled
   again from the start. **One ownership rule on pull:** a pulled record never merges with,
   restamps or deletes another account's row. A note or project row of another account, or a
   project of another account that owns one of the record's roots, defers the record until "Copy
   my memory into this account" (which also pulls everything again); a project record's winner and
   alias heads are chosen among the signed-in account's projects only, so another account's id or
   roots never reach its records. A layer id is shared by every account (`global`), so another
   account's layer row is replaced, but first its unsent text, base revision, base and state are
   parked with it (`vault_parked.payload_json`, `0010_vault_owned_drafts.sql`) and put back when
   that account signs in again; it is never kept as the other account's draft. A layer whose
   unsent text holds a secret is parked by key only and never replaced (the record waits).
   **The same rule holds for local writes** (final council round 3): the project resolver plans
   over the signed-in account's projects only, so opening a checkout whose roots another
   account's project owns resolves to that project's key and writes nothing to its row (no
   remote, root or revision; nothing queued) until the memory is copied in. A parked layer is put
   back only after its text passes the secret check: one holding a value that became secret
   meanwhile stays parked (listed as held in Settings → Sync, tried again every round) and is
   never written into the layer, its history or a draft; when it comes back after its account's
   own pull already rewrote the row, it is merged with that row on its parked base like any
   pending edit (a conflict keeps the row and offers the parked text as the draft).
   Whether a round ran with memory off is kept in `memory.db`, and the marker is cleared in the
   transaction that seeds the notes and moves the cursor back, so turning memory on, even after a
   crash or restart, seeds its notes and pulls again what was skipped.
3. Keys, through `rein-vault`: follow the relay's epoch list (above); open wraps from computers the
   person confirmed (`TrustedPeers` reads MCP sync's trust decisions: a computer counts only while
   rein-connect lists it with the key the person compared); claim the account's first key when the
   relay lists none (a new account, or after a reset); rotate when the listing carries
   `rekey_from`; wrap every held epoch for confirmed computers that lack one from this computer.
   A key gained, here or after an `old_epoch` refusal, pulls again from the start: `memory.db`
   remembers the key ids the pulls were replayed with and compares them with the ring every round,
   recording the new set in the transaction that moves the cursor back, so a key kept just before
   a crash still replays. A new epoch-1 key id means the vault was reset: every row of the account becomes
   never-synced again, the cursor starts over, and everything is seeded. Without epoch 1's key
   nothing syncs: the computer shows **Waiting for a trusted computer to share the key** and its
   changes wait.
4. Pull pages of 500 after the cursor. Each page is applied in one `BEGIN IMMEDIATE` transaction
   with the outbox triggers off, each record under its own savepoint: a record that cannot be
   written here is undone alone and set aside in `vault_bad` like one that does not open, so the
   rest of the page and the cursor still commit. Open (a record that does not open goes to
   `vault_bad`; the cursor moves past it, and it is pulled again when a key arrives) → never apply `rev ≤ sync_rev` (of the
   row or its tombstone) → the secret check → merge with a pending local edit → write the row, its
   base (`sync_json` / `sync_base_json`, the canonical payload of that revision) and a revision row
   whose actor is another computer and names no thread → advance the cursor. A note's
   `updated_at` is stored **as sent**, never the apply time, so WP01's 7-day rule reads the time of
   the edit; a pulled change counts as another thread lineage's. The cursor never goes back, even
   if rein-connect does.
5. Prepare the outbox (≤256 rows), seal each (`rid` from epoch 1's index key, a new UUIDv7 edit
   id in its canonical spelling, the current epoch) and push in chunks under 4 MiB. Accepted: the
   row is synced at that revision with the pushed payload as its base, and leaves the outbox unless
   it changed again meanwhile (`gen`). A note deleted while its push was out keeps its tombstone,
   and the delete goes out on the accepted revision; a note made local only meanwhile is withdrawn
   next. Stale: pull and merge, then push again (up to 6 passes a round; changes still waiting
   after them show **Syncing** and go again soon). `old_epoch`: take (or make) the newer key and
   push again; when no newer key reached this computer yet it **waits for the key**. A limit
   refusal shows **Some changes wait: your account reached a sync limit**, never "Up to date".

Triggers: a local change (the outbox's row count and generations, checked every 2 s while sync
runs, 2 s debounce), `SyncChanged{kind: vault}`, a sign-in, and every 5 minutes. Offline, the task
backs off from 30 s to 10 minutes.

### Secrets on push and pull

- **Push** (DESIGN §4.6 path 6): every kind, instruction layers and deletes included, goes through
  `detect` plus the live secret values (secret-card values, 1Password values, rein's tokens), over
  every field text can reach, ids included: a fork's project id names its remote, so a live value
  there would otherwise ride out in its notes, layer id and aliases. An id that holds one is never
  shown in Settings → Sync either. A hit is
  `held_secret`: never sealed, listed in Settings → Sync by kind (never value), and checked again
  every round, so removing the value lets it go. A record too large to seal is held the same way.
- **Pull** (path 7): a record that matches (the same fields) is **quarantined** in
  `vault_quarantine` with its revision (so the revision is never applied again and a local edit,
  even with no row here before, pushes on top of it; the accepted edit ends the quarantine). A
  delete that matches is set aside as unreadable. It is never written as a note or layer, so it
  is never injected or returned by a tool; Settings → Sync lists it for review. A title that is
  itself the secret is not shown.
- **A held edit stays in place** (a pending local edit the secret check flags, held already or
  not yet pushed): a pull never merges it, copies it into a draft or a proposal, or rewrites it.
  The row learns the clean peer revision as its base and the base the edit was made on is kept
  (`vault_unmerged`, `0011_vault_unmerged.sql`), so once the person removes the secret the edit is
  merged with the peer's on that base like any pending edit (a conflict keeps theirs in use and
  ours as the draft) instead of going out over it; a note's peer text waits under Needs review as
  a proposed change. Whether an edit is held is decided by what the next push would answer, never
  by a hold recorded for an older text: an edit saved clean after a hold merges with a peer edit
  pulled before its push (final council round 3). Anything a pull copies (a draft, a proposal)
  passes `mask_all` first, and the draft read masks again.

### Merge (`vault_merge.rs`, pure)

| Field | Rule |
|---|---|
| title + body + kind (one unit) | One side changed: take it. Both changed differently: theirs stays, ours becomes a **proposed change** of the head under Needs review on the computer that lost (a person's edit beats an agent's, and then theirs is the proposal). Agent-vs-agent siblings with word Jaccard ≥ 0.9 are dropped as duplicates |
| tags | 3-way set merge |
| status, pinned, accepted, superseded by, conflicts with | per field; both changed: person over agent, then theirs |
| `last_used_at` | the later |
| `valid_to` | the earlier |
| scope or project | theirs; a move of ours becomes the proposal |
| delete vs edit (one record id) | an agent's edit stays deleted; a person's edit restores the note; when the person had deleted it, the deleting computer says "“…” came back because it was edited on <computer>" |
| identical creates (different ids, one text, one scope) | the lower id survives; the other is superseded by it, on every computer |
| instruction layer | prose is never merged: theirs is in use and ours is kept as a **conflicted draft** (`prompt_layer_drafts`, one per layer and account), shown in the Instructions editor beside the text in use with **Use mine** (saved through the editor's checks; it syncs as the next revision) and **Keep theirs**. A draft has its own id, never reused (not the relay revision, which a reset or another account repeats); both actions name that id and the revision in use the person compared, and the daemon checks both, saves and forgets the draft in one write transaction, so a pull, a discard or a newer draft in between changes nothing and the dialog compares again. A draft is shown and decided on only while the layer in use is the signed-in account's (never over another account's row that occupies the shared slot), and "Use mine" checks the stored draft, not its masked display, against the secret check in that transaction: a value registered after it was shown refuses the save and keeps the draft. `inherit_global` merges per field |
| project record | roots and remotes are unions, the rest per field; two alias targets keep the lower id. On apply, WP08's winner function (`min(created_at, project_id)`) runs over every project sharing a root with the record **before** its roots are inserted (`memory_project_roots.root` is a primary key), for every incoming record; a project that becomes another's alias goes out as one edit |

A merged head that only repeats theirs keeps their `updated_at`, so losing a race never makes a
note look recently edited and never pushes again. A property test runs random interleavings of
edits, deletes, pushes and pulls on three computers and checks they all end with the relay's
records.

### Settings

- **Labs → Sync memory and instructions (end-to-end encrypted)**: the account's switch (only an
  app a person signed in to may turn it). Notes sync on computers where memory is on; layers and
  project records sync either way.
- **Settings → Sync** (each computer under All computers), read again every 5 s while open, and
  after a trust decision vault sync runs at once: the state, "N changes waiting to sync",
  this computer's key fingerprint, the computers to trust ("Trust <name> with end-to-end data (MCP
  secrets, memory, instructions)?", one decision with MCP sync's, answered in the app on the
  computer itself), held and quarantined records with reasons, records that did not open, rows of
  another account with "Copy my memory into this account", and restore notices.
- While sync is on, Settings → Instructions edits the layers once instead of per computer
  (DL-40): they are the same everywhere.

### Tests

`crates/rein-memory/src/vault/tests.rs` runs the engine against an in-process compare-and-swap
relay: E1–E7, delete vs edit in both push orders, a crash between push and answer, the delete
replay guard and undelete base, `updated_at` kept as sent, seeding (phase-1 rows, a `local_only`
flip, a folder moved onto a repository), a layer holding a live secret, a pulled secret, account
switch and copy-in, an unopenable record, 1,200 records in pages, and a vault reset.
`vault_codec.rs` holds the golden record and the refusal of every never-synced class;
`vault_merge.rs` the merge rules and the three-computer property test;
`crates/rein-daemon/src/vault/worker/tests.rs` the task with real sealing and key wraps against a
fake rein-connect (two trusted computers; a new computer that waits for the key until trusted;
the switch off; a genesis whose answer was lost; a reset with keys held; a recorded revoke; a key
reaching a computer through the one it trusts; a limit refusal; a newer epoch not shared yet;
notes skipped while memory was off, across a restart).
`crates/rein-daemon/src/vault/worker/relay_tests.rs` runs two daemons against the **real**
rein-connect (router, Postgres schema, vault routes), sealing, pushing, pulling and opening every
kind of record, an edit and a delete included (`./scripts/test-connect.sh`).
`crates/rein-connect/tests/vault_sync.rs` covers the relay alone, with canonical id spellings, a
record whose author device was swept, a recorded revoke, and needs per sender.
