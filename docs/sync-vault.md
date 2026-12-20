# The vault: end-to-end-encrypted sync of memory, projects and instructions

The vault is how memory notes, project records and instruction layers will sync between the
computers of one rein account (ADR-248). rein-connect carries them as ciphertext under a key it
never holds, and orders writes per record. This page describes the key and the relay. The daemon
worker, outbox, merge rules and the UI arrive with the next work package (ADR-249); until then
nothing in the daemon uses the vault, and the account switch is off.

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
  shows it was replaced (a lost claim, or a reset that made a new epoch 1).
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
| `GET /v1/vault/wraps` | Every epoch, the wraps addressed to the caller (sealed to its current key by a computer with its current key), and which other daemons lack a wrap of which epochs. |
| `PUT /v1/vault/wraps` | Store wraps. One for an unknown epoch, for a recipient that is not an approved daemon of the account, for the pusher itself, or naming keys either computer no longer has, is dropped. |
| `POST /v1/vault/push` | Up to 256 records, 4 MiB of ciphertext. Carries `x-rein-vault-sync-revision`, the switch revision the daemon read as on. |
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
transaction as the MCP packet delete. The surviving daemons then rotate (WP10): the first to win
the epoch claim wraps the new key to the computers its person trusts.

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
  or below one they hold (ADR-249).
- Epoch 1's only holder is lost: a person resets the vault and the daemons start over from their
  replicas.

## Handoff to the daemon (ADR-249)

- Run one vault sync task per daemon; key changes go through `VaultKeyStore::update`.
- A daemon that cannot get the current epoch (no confirmed computer has shared it) cannot push,
  because the relay refuses older epochs. It rotates again only after a timeout and only if no
  computer its person confirmed holds the current epoch.
- A new epoch-1 key id in the relay's key list means the vault was reset: detach, reset the
  cursor, claim or wait for the new key, and seed again.
