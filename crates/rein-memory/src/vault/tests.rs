//! The vault engine against an in-process relay that orders writes per
//! record by compare-and-swap, as rein-connect does (ADR-248). Records go
//! as plaintext here; sealing is the daemon's (its worker tests cover it).

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Utc;
use rein_core::secrets::LiveSecrets;
use rein_protocol::vault_sync::VaultKind;
use rein_protocol::{
    HarnessKind, MemoryId, MemoryKind, MemoryOrigin, MemoryScopeKind, MemoryStatus, ThreadId,
};

use super::*;
use crate::layers::{LayerId, LayerStore, PutOutcome};
use crate::store::{Change, NewMemory};
use crate::vault_codec::{RecordOrigin, RecordSource};

const ACCOUNT: &str = "https://connect.test user:u1";
const OTHER: &str = "https://connect.test user:u2";

fn root(c: char) -> String {
    std::iter::repeat_n(c, 40).collect()
}

fn git(c: char) -> String {
    format!("git:{}", root(c))
}

fn note(
    scope: MemoryScopeKind,
    scope_id: &str,
    title: &str,
    body: &str,
    person: bool,
) -> NewMemory {
    NewMemory {
        kind: Some(MemoryKind::Fact),
        scope_kind: scope,
        scope_id: scope_id.into(),
        title: title.into(),
        body: body.into(),
        details: None,
        tags: Vec::new(),
        origin: if person {
            MemoryOrigin::UserAuthored
        } else {
            MemoryOrigin::AgentProposed
        },
        status: MemoryStatus::Active,
        pinned: false,
        accepted: person,
        local_only: false,
        external_ctx: false,
        origin_model: None,
        proposal: None,
        source_harness: (!person).then_some(HarnessKind::Codex),
        source_thread_id: (!person).then(|| ThreadId::new("th_a")),
        source_turn_id: None,
        expires_at: None,
    }
}

fn agent() -> Actor {
    Actor::Agent {
        harness: HarnessKind::Codex,
        thread_id: ThreadId::new("th_b"),
    }
}

/// rein-connect's ordering, in memory: the latest revision per record,
/// accepted only on the revision it is based on.
#[derive(Default)]
struct Relay {
    slots: BTreeMap<(String, String), Slot>,
    seq: u64,
    stale: u32,
}

#[derive(Clone)]
struct Slot {
    rev: u64,
    seq: u64,
    deleted: bool,
    author: String,
    plaintext: Vec<u8>,
}

impl Relay {
    fn push(&mut self, device: &str, out: Vec<Outgoing>) -> Vec<Acked> {
        let mut acked = Vec::new();
        for outgoing in out {
            let key = (
                outgoing.kind.as_str().to_owned(),
                outgoing.rid_logical.clone(),
            );
            let stored = self.slots.get(&key).map_or(0, |slot| slot.rev);
            if stored != outgoing.base_rev {
                self.stale += 1;
                continue;
            }
            self.seq += 1;
            self.slots.insert(
                key,
                Slot {
                    rev: stored + 1,
                    seq: self.seq,
                    deleted: outgoing.deleted,
                    author: device.into(),
                    plaintext: outgoing.plaintext.clone(),
                },
            );
            acked.push(Acked {
                rid: outgoing.rid_logical.clone(),
                rev: stored + 1,
                outgoing,
            });
        }
        acked
    }

    fn put(&mut self, kind: VaultKind, rid: &str, deleted: bool, plaintext: Vec<u8>) {
        self.seq += 1;
        let key = (kind.as_str().to_owned(), rid.to_owned());
        let rev = self.slots.get(&key).map_or(0, |slot| slot.rev) + 1;
        self.slots.insert(
            key,
            Slot {
                rev,
                seq: self.seq,
                deleted,
                author: "dev_other".into(),
                plaintext,
            },
        );
    }

    fn pull(&self, after: u64, limit: usize) -> (Vec<Incoming>, u64, bool) {
        let mut found: Vec<(&(String, String), &Slot)> = self
            .slots
            .iter()
            .filter(|(_, slot)| slot.seq > after)
            .collect();
        found.sort_by_key(|(_, slot)| slot.seq);
        let more = found.len() > limit;
        found.truncate(limit);
        let next = found.last().map_or(after, |(_, slot)| slot.seq);
        let page = found
            .into_iter()
            .map(|((kind, rid), slot)| Incoming {
                kind: VaultKind::parse(kind).unwrap(),
                rid: rid.clone(),
                rev: slot.rev,
                deleted: slot.deleted,
                author_device: slot.author.clone(),
                opened: Ok(slot.plaintext.clone()),
            })
            .collect();
        (page, next, more)
    }
}

async fn machine() -> MemoryStore {
    let store = MemoryStore::in_memory().await.unwrap();
    store.vault_attach(ACCOUNT, Seed::All).await.unwrap();
    store
}

async fn pull(store: &MemoryStore, relay: &Relay) {
    loop {
        let after = store.vault_cursor(ACCOUNT).await.unwrap();
        let (page, next, more) = relay.pull(after, 500);
        store.vault_apply(ACCOUNT, &page, next, true).await.unwrap();
        if !more {
            break;
        }
    }
}

async fn push(store: &MemoryStore, relay: &mut Relay, device: &str) {
    let out = store.vault_prepare(ACCOUNT, true).await.unwrap();
    let acked = relay.push(device, out);
    store.vault_acked(ACCOUNT, &acked).await.unwrap();
}

/// One sync, as the worker runs it: pull, then push, until nothing is left.
async fn sync(store: &MemoryStore, relay: &mut Relay, device: &str) {
    for _ in 0..8 {
        pull(store, relay).await;
        let out = store.vault_prepare(ACCOUNT, true).await.unwrap();
        if out.is_empty() {
            return;
        }
        let acked = relay.push(device, out);
        store.vault_acked(ACCOUNT, &acked).await.unwrap();
    }
    panic!("sync never settled");
}

async fn live_ids(store: &MemoryStore) -> Vec<(String, String, String)> {
    sqlx::query_as("SELECT id, status, body FROM memories WHERE proposal_json IS NULL ORDER BY id")
        .fetch_all(store.pool())
        .await
        .unwrap()
}

async fn count(store: &MemoryStore, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

async fn waiting(store: &MemoryStore) -> u32 {
    store
        .vault_counts(Some(ACCOUNT), true)
        .await
        .unwrap()
        .waiting
}

#[tokio::test]
async fn every_write_and_delete_enqueues_in_its_own_transaction() {
    let store = machine().await;
    let a = store
        .insert(
            note(MemoryScopeKind::Global, "global", "A", "one", true),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    let b = store
        .insert(
            note(MemoryScopeKind::Global, "global", "B", "two", true),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    assert_eq!(waiting(&store).await, 2);
    let relay = &mut Relay::default();
    sync(&store, relay, "dev_a").await;
    assert_eq!(waiting(&store).await, 0);
    // WP01 links a conflict pair without a revision bump: both rows go.
    sqlx::query("UPDATE memories SET conflicts_with = ? WHERE id = ?")
        .bind(b.id.as_str())
        .bind(a.id.as_str())
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE memories SET conflicts_with = ? WHERE id = ?")
        .bind(a.id.as_str())
        .bind(b.id.as_str())
        .execute(store.pool())
        .await
        .unwrap();
    assert_eq!(waiting(&store).await, 2);
    sync(&store, relay, "dev_a").await;
    // A hard delete is the same record, marked deleted.
    store.delete(&a.id, &Actor::User).await.unwrap();
    let out = store.vault_prepare(ACCOUNT, true).await.unwrap();
    let delete = out.iter().find(|o| o.logical_id == a.id.as_str()).unwrap();
    assert!(delete.deleted);
    assert_eq!(delete.base_rev, 2);
    // Project records: a revision bump alone enqueues the record.
    sqlx::query(
        "INSERT INTO memory_project_registry (project_id, display_name, created_at, updated_at) \
         VALUES (?, 'rein', 'x', 'x')",
    )
    .bind(git('a'))
    .execute(store.pool())
    .await
    .unwrap();
    sync(&store, relay, "dev_a").await;
    sqlx::query("UPDATE memory_project_registry SET revision = revision + 1 WHERE project_id = ?")
        .bind(git('a'))
        .execute(store.pool())
        .await
        .unwrap();
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM vault_outbox WHERE kind = 'project'"
        )
        .await,
        1
    );
}

/// A crash between the push and its answer loses nothing and duplicates
/// nothing: the row stays queued, the push again is stale, and the pull
/// settles it.
#[tokio::test]
async fn a_crash_mid_push_loses_nothing() {
    let store = machine().await;
    store
        .insert(
            note(MemoryScopeKind::Global, "global", "A", "one", true),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    let relay = &mut Relay::default();
    let out = store.vault_prepare(ACCOUNT, true).await.unwrap();
    // rein-connect stored it; the worker died before recording the answer.
    let _lost = relay.push("dev_a", out);
    assert_eq!(waiting(&store).await, 1);
    sync(&store, relay, "dev_a").await;
    assert_eq!(waiting(&store).await, 0);
    assert_eq!(relay.slots.len(), 1);
}

/// E1: an offline tag edit and an offline body edit both survive.
#[tokio::test]
async fn e1_offline_tag_and_body_edits_both_survive() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let m = a
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Build",
                "Use make.",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    a.update(
        &m.id,
        Change {
            tags: Some(vec!["build".into()]),
            ..Change::default()
        },
        &Actor::User,
        "t",
        None,
    )
    .await
    .unwrap();
    b.update(
        &m.id,
        Change {
            body: Some("Use just.".into()),
            ..Change::default()
        },
        &Actor::User,
        "t",
        None,
    )
    .await
    .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    sync(&a, relay, "dev_a").await;
    for store in [&a, &b] {
        let note = store
            .get(&m.id, &crate::Access::Everything)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(note.body, "Use just.");
        assert_eq!(note.tags, vec!["build".to_owned()]);
    }
}

/// E2: two prose edits: the first one in stays live, the other becomes a
/// change waiting for review on the computer that lost.
#[tokio::test]
async fn e2_two_prose_edits_keep_one_and_suggest_the_other() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let m = a
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Deploy",
                "Run the deploy script.",
                false,
            ),
            &agent(),
            "t",
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    let edit = |body: &'static str| Change {
        body: Some(body.into()),
        ..Change::default()
    };
    a.update(
        &m.id,
        edit("Deploys go through the release workflow only."),
        &agent(),
        "t",
        None,
    )
    .await
    .unwrap();
    b.update(
        &m.id,
        edit("Run scripts/deploy.sh with the prod profile."),
        &agent(),
        "t",
        None,
    )
    .await
    .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    sync(&a, relay, "dev_a").await;
    for store in [&a, &b] {
        let note = store
            .get(&m.id, &crate::Access::Everything)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(note.body, "Deploys go through the release workflow only.");
    }
    assert_eq!(
        count(
            &b,
            "SELECT COUNT(*) FROM memories WHERE proposal_json IS NOT NULL"
        )
        .await,
        1,
        "B keeps its text as a proposed change"
    );
    let proposal: String =
        sqlx::query_scalar("SELECT body FROM memories WHERE proposal_json IS NOT NULL")
            .fetch_one(b.pool())
            .await
            .unwrap();
    assert_eq!(proposal, "Run scripts/deploy.sh with the prod profile.");
}

/// E3, both push orders: an agent's edit never brings back a note the
/// person deleted; every computer ends deleted, the one that pushed second
/// was told its push was stale, and a later remember is refused by the
/// synced tombstone.
#[tokio::test]
async fn e3_delete_against_an_agent_edit_stays_deleted_in_both_orders() {
    for delete_first in [true, false] {
        let (a, b, c) = (machine().await, machine().await, machine().await);
        let relay = &mut Relay::default();
        let m = a
            .insert(
                note(
                    MemoryScopeKind::Global,
                    "global",
                    "Ports",
                    "The API listens on 8080.",
                    false,
                ),
                &agent(),
                "t",
            )
            .await
            .unwrap();
        for (store, device) in [(&a, "dev_a"), (&b, "dev_b"), (&c, "dev_c")] {
            sync(store, relay, device).await;
        }
        a.delete(&m.id, &Actor::User).await.unwrap();
        b.update(
            &m.id,
            Change {
                body: Some("The API listens on 9090.".into()),
                ..Change::default()
            },
            &agent(),
            "t",
            None,
        )
        .await
        .unwrap();
        if delete_first {
            push(&a, relay, "dev_a").await;
            push(&b, relay, "dev_b").await;
        } else {
            push(&b, relay, "dev_b").await;
            push(&a, relay, "dev_a").await;
        }
        assert_eq!(relay.stale, 1, "the second push is stale (one record id)");
        for _ in 0..2 {
            for (store, device) in [(&a, "dev_a"), (&b, "dev_b"), (&c, "dev_c")] {
                sync(store, relay, device).await;
            }
        }
        for store in [&a, &b, &c] {
            assert!(
                store
                    .get(&m.id, &crate::Access::Everything)
                    .await
                    .unwrap()
                    .is_none(),
                "delete_first={delete_first}"
            );
        }
        // Every computer refuses the deleted text, B (whose own edit lost)
        // included (final council C P1-13).
        let hash = crate::model::content_hash("Ports", "The API listens on 8080.");
        for store in [&a, &b, &c] {
            assert!(
                store
                    .is_tombstoned(&hash, MemoryScopeKind::Global, "global")
                    .await
                    .unwrap(),
                "delete_first={delete_first}"
            );
        }
        assert!(relay.slots.values().all(|slot| slot.deleted));
    }
}

/// E4: two computers archive one note: nothing to merge, nothing kept.
#[tokio::test]
async fn e4_a_concurrent_archive_is_a_no_op() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let m = a
        .insert(
            note(MemoryScopeKind::Global, "global", "X", "y", true),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    let archive = || Change {
        status: Some(MemoryStatus::Archived),
        ..Change::default()
    };
    a.update(&m.id, archive(), &Actor::User, "t", None)
        .await
        .unwrap();
    b.update(&m.id, archive(), &Actor::User, "t", None)
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    for store in [&a, &b] {
        assert_eq!(live_ids(store).await[0].1, "archived");
        assert_eq!(
            count(
                store,
                "SELECT COUNT(*) FROM memories WHERE proposal_json IS NOT NULL"
            )
            .await,
            0
        );
    }
}

/// E5 (and two computers seeding the same phase-1 notes): identical
/// creates converge on the lower id.
#[tokio::test]
async fn e5_identical_creates_keep_the_lower_id() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let one = a
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Editor",
                "Prefers Helix.",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    let two = b
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Editor",
                "Prefers Helix.",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    for _ in 0..3 {
        sync(&a, relay, "dev_a").await;
        sync(&b, relay, "dev_b").await;
    }
    let (low, high) = if one.id.as_str() < two.id.as_str() {
        (one.id, two.id)
    } else {
        (two.id, one.id)
    };
    for store in [&a, &b] {
        let survivor = store
            .get(&low, &crate::Access::Everything)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(survivor.status, MemoryStatus::Active);
        let loser = store
            .get(&high, &crate::Access::Everything)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loser.status, MemoryStatus::Superseded);
        assert_eq!(loser.superseded_by.as_ref(), Some(&low));
    }
}

/// E6: a layer edited on two computers: the first in stays live, the other
/// computer keeps its text as a conflicted draft. Nothing is lost.
#[tokio::test]
async fn e6_a_layer_race_keeps_a_draft() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let (la, lb) = (LayerStore::new(a.clone()), LayerStore::new(b.clone()));
    let now = Utc::now();
    la.put(&LayerId::Global, "Use pnpm.", true, 0, "person", now)
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    let revision = lb.get(&LayerId::Global).await.unwrap().unwrap().revision;
    let a_rev = la.get(&LayerId::Global).await.unwrap().unwrap().revision;
    la.put(&LayerId::Global, "Use bun.", true, a_rev, "person", now)
        .await
        .unwrap();
    let saved = lb
        .put(
            &LayerId::Global,
            "Use pnpm. Prefer small commits.",
            true,
            revision,
            "person",
            now,
        )
        .await
        .unwrap();
    assert!(matches!(saved, PutOutcome::Saved(_)));
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    for layers in [&la, &lb] {
        assert_eq!(
            layers.get(&LayerId::Global).await.unwrap().unwrap().body,
            "Use bun."
        );
    }
    let draft = b.vault_draft("global").await.unwrap().unwrap();
    assert_eq!(draft.body, "Use pnpm. Prefer small commits.");
    assert_eq!(draft.from_device, "dev_a");
    assert!(a.vault_draft("global").await.unwrap().is_none());
    // Council A A4 (round 2): forgetting names the draft shown and the
    // revision in use it was compared with; another draft, or a layer that
    // moved on, forgets nothing.
    let head = lb.get(&LayerId::Global).await.unwrap().unwrap().revision;
    assert!(
        !b.vault_discard_draft("global", draft.draft_id + 1, head)
            .await
            .unwrap()
    );
    assert!(
        !b.vault_discard_draft("global", draft.draft_id, head + 1)
            .await
            .unwrap()
    );
    assert!(b.vault_draft("global").await.unwrap().is_some());
    assert!(
        b.vault_discard_draft("global", draft.draft_id, head)
            .await
            .unwrap()
    );
    assert!(b.vault_draft("global").await.unwrap().is_none());
}

/// E7: one repository registered under two keys on two computers converges
/// on the older key; the newer is its alias, and its notes read through it.
/// The winner runs before the roots go in, so the shared root raises no
/// primary-key error.
#[tokio::test]
async fn e7_a_duplicate_project_becomes_an_alias() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    for (store, id, created, roots) in [
        (
            &a,
            git('a'),
            "2026-01-01T00:00:00.000000Z",
            vec![root('a'), root('b')],
        ),
        (&b, git('b'), "2026-02-01T00:00:00.000000Z", vec![root('b')]),
    ] {
        sqlx::query(
            "INSERT INTO memory_project_registry (project_id, display_name, created_at, \
             updated_at) VALUES (?, 'rein', ?, ?)",
        )
        .bind(&id)
        .bind(created)
        .bind(created)
        .execute(store.pool())
        .await
        .unwrap();
        for r in roots {
            sqlx::query("INSERT INTO memory_project_roots (root, project_id) VALUES (?, ?)")
                .bind(r)
                .bind(&id)
                .execute(store.pool())
                .await
                .unwrap();
        }
    }
    let m = b
        .insert(
            note(
                MemoryScopeKind::Project,
                &git('b'),
                "Lint",
                "Run biome from apps/ui.",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    for _ in 0..2 {
        sync(&a, relay, "dev_a").await;
        sync(&b, relay, "dev_b").await;
    }
    for store in [&a, &b] {
        let (head, aliases) = store.project_alias_set(&git('b')).await.unwrap();
        assert_eq!(head, git('a'));
        assert_eq!(aliases, vec![git('b')]);
    }
    assert!(
        a.get(&m.id, &crate::Access::Everything)
            .await
            .unwrap()
            .is_some()
    );
}

/// DL-59: after a delete at revision 5, a replayed revision-4 page does not
/// bring the note back, and an undelete is based on revision 5.
#[tokio::test]
async fn a_replayed_older_revision_never_recreates_a_deleted_note() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let m = a
        .insert(
            note(MemoryScopeKind::Global, "global", "T", "v1", true),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    let mut rev4 = Vec::new();
    for body in ["v2", "v3", "v4"] {
        a.update(
            &m.id,
            Change {
                body: Some(body.into()),
                ..Change::default()
            },
            &Actor::User,
            "t",
            None,
        )
        .await
        .unwrap();
        sync(&a, relay, "dev_a").await;
        rev4 = relay.slots.values().next().unwrap().plaintext.clone();
    }
    a.delete(&m.id, &Actor::User).await.unwrap();
    sync(&a, relay, "dev_a").await;
    assert_eq!(relay.slots.values().next().unwrap().rev, 5);
    sync(&b, relay, "dev_b").await;
    let replay = Incoming {
        kind: VaultKind::Memory,
        rid: m.id.as_str().into(),
        rev: 4,
        deleted: false,
        author_device: "dev_a".into(),
        opened: Ok(rev4),
    };
    for store in [&a, &b] {
        let applied = store
            .vault_apply(ACCOUNT, std::slice::from_ref(&replay), 99, true)
            .await
            .unwrap();
        assert_eq!(applied.skipped, 1);
        assert!(
            store
                .get(&m.id, &crate::Access::Everything)
                .await
                .unwrap()
                .is_none()
        );
    }
    // The person brings it back here (the same id): it goes on revision 5.
    sqlx::query(
        "INSERT INTO memories (id, category, kind, scope_kind, scope_id, title, body, origin, \
         status, verification, accepted, created_at, updated_at, content_hash) \
         VALUES (?, 'project', 'fact', 'global', 'global', 'T', 'v5', 'user_authored', 'active', \
         'user_stated', 1, 'x', 'x', 'h')",
    )
    .bind(m.id.as_str())
    .execute(b.pool())
    .await
    .unwrap();
    let out = b.vault_prepare(ACCOUNT, true).await.unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].base_rev, 5);
    assert!(!out[0].deleted);
}

/// DL-58: a pulled note keeps the `updated_at` it was sent with, and its
/// latest revision names no thread (another computer is another lineage).
#[tokio::test]
async fn a_pulled_note_keeps_its_updated_at() {
    let b = machine().await;
    let mut relay = Relay::default();
    let month_ago = crate::store::ts(Utc::now() - chrono::TimeDelta::days(30));
    let record = MemoryRecord {
        v: 1,
        id: "mem_0190a0b0-0000-7000-8000-00000000abcd".into(),
        scope: "global".into(),
        project_id: None,
        kind: "fact".into(),
        title: "Old".into(),
        body: "A note last edited a month ago.".into(),
        tags: Vec::new(),
        status: "active".into(),
        pinned: false,
        origin: RecordOrigin::Agent,
        accepted: false,
        superseded_by: None,
        conflicts_with: None,
        valid_to: None,
        source: RecordSource {
            harness: Some("codex".into()),
            model: None,
            device: None,
        },
        created_at: month_ago.clone(),
        updated_at: month_ago.clone(),
        last_used_at: None,
        content_hash: crate::model::content_hash("Old", "A note last edited a month ago."),
    };
    relay.put(
        VaultKind::Memory,
        &record.id,
        false,
        codec::canonical(&record),
    );
    sync(&b, &mut relay, "dev_b").await;
    let id = MemoryId::new(record.id.clone());
    let stored: String = sqlx::query_scalar("SELECT updated_at FROM memories WHERE id = ?")
        .bind(id.as_str())
        .fetch_one(b.pool())
        .await
        .unwrap();
    assert_eq!(stored, month_ago);
    assert_eq!(b.latest_actor_thread(&id).await.unwrap(), Some(None));
}

/// DL-52: rows from before sync are seeded when the account is attached,
/// pushed once, arrive on a second computer, and seeding again pushes
/// nothing new.
#[tokio::test]
async fn seeding_uploads_what_already_exists() {
    let a = MemoryStore::in_memory().await.unwrap();
    for i in 0..3 {
        a.insert(
            note(
                MemoryScopeKind::Global,
                "global",
                &format!("N{i}"),
                "body",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    }
    let layers = LayerStore::new(a.clone());
    let now = Utc::now();
    layers
        .put(&LayerId::Global, "Be brief.", true, 0, "person", now)
        .await
        .unwrap();
    layers
        .put(
            &LayerId::Project(git('a')),
            "Use pnpm.",
            true,
            0,
            "person",
            now,
        )
        .await
        .unwrap();
    // A phase-1 database: nothing was ever queued.
    sqlx::query("DELETE FROM vault_outbox")
        .execute(a.pool())
        .await
        .unwrap();
    let attached = a.vault_attach(ACCOUNT, Seed::All).await.unwrap();
    assert_eq!(attached, Attach::First { seeded: 5 });
    assert_eq!(waiting(&a).await, 5);
    let relay = &mut Relay::default();
    sync(&a, relay, "dev_a").await;
    assert_eq!(waiting(&a).await, 0);
    let b = machine().await;
    sync(&b, relay, "dev_b").await;
    assert_eq!(count(&b, "SELECT COUNT(*) FROM memories").await, 3);
    assert_eq!(count(&b, "SELECT COUNT(*) FROM prompt_layers").await, 2);
    assert_eq!(a.vault_seed(ACCOUNT, Seed::All).await.unwrap(), 0);

    // A note kept on this computer arrives once that is turned off.
    let local = a
        .insert(
            NewMemory {
                local_only: true,
                ..note(MemoryScopeKind::Global, "global", "Mine", "only here", true)
            },
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    assert!(
        b.get(&local.id, &crate::Access::Everything)
            .await
            .unwrap()
            .is_none()
    );
    a.update(
        &local.id,
        Change {
            local_only: Some(false),
            ..Change::default()
        },
        &Actor::User,
        "t",
        None,
    )
    .await
    .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    assert!(
        b.get(&local.id, &crate::Access::Everything)
            .await
            .unwrap()
            .is_some()
    );

    // A folder's notes moved onto a repository project arrive.
    let folder = a
        .insert(
            note(
                MemoryScopeKind::Project,
                "path:abc",
                "Folder",
                "a folder note",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    assert!(
        b.get(&folder.id, &crate::Access::Everything)
            .await
            .unwrap()
            .is_none()
    );
    a.move_notes("path:abc", &git('a'), None, &Actor::User)
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    assert!(
        b.get(&folder.id, &crate::Access::Everything)
            .await
            .unwrap()
            .is_some()
    );
}

struct Values(Vec<String>);

impl LiveSecrets for Values {
    fn contains_live_secret(&self, text: &str) -> bool {
        self.0.iter().any(|value| text.contains(value.as_str()))
    }
}

/// DL-53: a layer holding a live secret-card value is held, never sealed.
#[tokio::test]
async fn a_layer_with_a_live_secret_is_held() {
    let a = machine().await;
    let value = ["correct", "horse", "battery", "41"].join("-");
    a.set_live_secrets(Arc::new(Values(vec![value.clone()])));
    LayerStore::new(a.clone())
        .put(
            &LayerId::Global,
            &format!("Staging sign-in uses {value} today."),
            true,
            0,
            "person",
            Utc::now(),
        )
        .await
        .unwrap();
    let out = a.vault_prepare(ACCOUNT, true).await.unwrap();
    assert!(out.is_empty());
    let counts = a.vault_counts(Some(ACCOUNT), true).await.unwrap();
    assert_eq!(counts.held.len(), 1);
    assert_eq!(counts.held[0].reason, "secret:live_value");
    // Once the value is gone from the layer it goes out.
    let layers = LayerStore::new(a.clone());
    let revision = layers
        .get(&LayerId::Global)
        .await
        .unwrap()
        .unwrap()
        .revision;
    layers
        .put(
            &LayerId::Global,
            "Ask the team for staging access.",
            true,
            revision,
            "person",
            Utc::now(),
        )
        .await
        .unwrap();
    assert_eq!(a.vault_prepare(ACCOUNT, true).await.unwrap().len(), 1);
}

/// Path 7: a pulled note that holds a credential is quarantined: kept for
/// convergence, never written as a note, listed for review.
#[tokio::test]
async fn a_pulled_secret_is_quarantined() {
    let b = machine().await;
    let mut relay = Relay::default();
    let token = format!("{}{}", "ghp_", "x".repeat(36));
    let mut record = crate::vault_merge::tests_support::record("mem_q", "Token", "placeholder");
    record.body = format!("Use {token} for the API.");
    relay.put(VaultKind::Memory, "mem_q", false, codec::canonical(&record));
    sync(&b, &mut relay, "dev_b").await;
    assert_eq!(count(&b, "SELECT COUNT(*) FROM memories").await, 0);
    let counts = b.vault_counts(Some(ACCOUNT), true).await.unwrap();
    assert_eq!(counts.quarantined.len(), 1);
    assert_eq!(counts.quarantined[0].reason, "secret:api_key");
    // A replay of the same revision is not quarantined again.
    let applied = b
        .vault_apply(ACCOUNT, &relay.pull(0, 10).0, 1, true)
        .await
        .unwrap();
    assert_eq!(applied.skipped, 1);
}

/// F7: rows of one account are never pushed to another; copying them in
/// is the person's choice.
#[tokio::test]
async fn another_account_gets_nothing_until_copied_in() {
    let a = machine().await;
    let m = a
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Mine",
                "account one",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    let relay = &mut Relay::default();
    sync(&a, relay, "dev_a").await;
    assert_eq!(
        a.vault_attach(OTHER, Seed::All).await.unwrap(),
        Attach::Switched {
            from: ACCOUNT.into()
        }
    );
    a.update(
        &m.id,
        Change {
            body: Some("edited".into()),
            ..Change::default()
        },
        &Actor::User,
        "t",
        None,
    )
    .await
    .unwrap();
    assert!(a.vault_prepare(OTHER, true).await.unwrap().is_empty());
    assert_eq!(a.vault_counts(Some(OTHER), true).await.unwrap().detached, 1);
    assert_eq!(a.vault_copy_into(OTHER, Seed::All).await.unwrap(), 1);
    let out = a.vault_prepare(OTHER, true).await.unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].base_rev, 0);
}

/// F8: a record that does not open goes to `vault_bad` and the cursor moves
/// past it.
#[tokio::test]
async fn an_unopenable_record_is_set_aside() {
    let b = machine().await;
    let bad = Incoming {
        kind: VaultKind::Memory,
        rid: "rid".into(),
        rev: 1,
        deleted: false,
        author_device: "dev_a".into(),
        opened: Err("the record could not be opened".into()),
    };
    let applied = b.vault_apply(ACCOUNT, &[bad], 7, true).await.unwrap();
    assert_eq!(applied.bad, 1);
    assert_eq!(b.vault_cursor(ACCOUNT).await.unwrap(), 7);
    assert_eq!(b.vault_counts(Some(ACCOUNT), true).await.unwrap().bad, 1);
}

/// 1,200 records arrive in pages of 500; applying them again changes
/// nothing.
#[tokio::test]
async fn a_large_pull_pages_and_replays_idempotently() {
    let b = machine().await;
    let mut relay = Relay::default();
    for i in 0..1200 {
        let id = format!("mem_{i:05}");
        let record = crate::vault_merge::tests_support::record(
            &id,
            &format!("Note {i}"),
            &format!("body {i}"),
        );
        relay.put(VaultKind::Memory, &id, false, codec::canonical(&record));
    }
    let mut pages = 0;
    loop {
        let after = b.vault_cursor(ACCOUNT).await.unwrap();
        let (page, next, more) = relay.pull(after, 500);
        b.vault_apply(ACCOUNT, &page, next, true).await.unwrap();
        pages += 1;
        if !more {
            break;
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(count(&b, "SELECT COUNT(*) FROM memories").await, 1200);
    b.vault_reset_cursor(ACCOUNT).await.unwrap();
    pull(&b, &relay).await;
    assert_eq!(count(&b, "SELECT COUNT(*) FROM memories").await, 1200);
    assert_eq!(
        count(&b, "SELECT COUNT(*) FROM memory_revisions").await,
        1200
    );
    assert_eq!(waiting(&b).await, 0);
}

/// A vault reset on rein-connect (another epoch-1 key id): everything here
/// is unsynced again and goes out as creates.
#[tokio::test]
async fn a_vault_reset_seeds_everything_again() {
    let a = machine().await;
    let relay = &mut Relay::default();
    a.insert(
        note(MemoryScopeKind::Global, "global", "A", "one", true),
        &Actor::User,
        "t",
    )
    .await
    .unwrap();
    assert!(!a.vault_key_seen(ACCOUNT, "key-1", Seed::All).await.unwrap());
    sync(&a, relay, "dev_a").await;
    assert_eq!(waiting(&a).await, 0);
    assert!(!a.vault_key_seen(ACCOUNT, "key-1", Seed::All).await.unwrap());
    assert!(a.vault_key_seen(ACCOUNT, "key-2", Seed::All).await.unwrap());
    assert_eq!(waiting(&a).await, 1);
    assert_eq!(a.vault_cursor(ACCOUNT).await.unwrap(), 0);
    let out = a.vault_prepare(ACCOUNT, true).await.unwrap();
    assert_eq!(out[0].base_rev, 0);
}

/// A note that already synced and is then kept on one computer (local only)
/// is deleted on the others: its delete goes out on the synced revision, the
/// row stays here, nothing more is sent for it, and nothing pulled later
/// brings another computer's text back or drops it here.
#[tokio::test]
async fn a_synced_note_made_local_only_is_deleted_elsewhere_and_kept_here() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let m = a
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Mine",
                "shared for now",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    assert!(
        b.get(&m.id, &crate::Access::Everything)
            .await
            .unwrap()
            .is_some()
    );
    let shared = relay
        .slots
        .get(&("memory".to_owned(), m.id.as_str().to_owned()))
        .expect("the synced record")
        .plaintext
        .clone();

    a.update(
        &m.id,
        Change {
            local_only: Some(true),
            ..Change::default()
        },
        &Actor::User,
        "t",
        None,
    )
    .await
    .unwrap();
    let out = a.vault_prepare(ACCOUNT, true).await.unwrap();
    let delete = out
        .iter()
        .find(|o| o.logical_id == m.id.as_str())
        .expect("a delete for the note");
    assert!(delete.deleted);
    assert_eq!(delete.base_rev, 1);
    let acked = relay.push("dev_a", out);
    a.vault_acked(ACCOUNT, &acked).await.unwrap();
    assert_eq!(waiting(&a).await, 0);
    let kept = a
        .get(&m.id, &crate::Access::Everything)
        .await
        .unwrap()
        .expect("kept on this computer");
    assert!(kept.local_only);

    // The other computer drops it, and its tombstone refuses it again.
    sync(&b, relay, "dev_b").await;
    assert!(
        b.get(&m.id, &crate::Access::Everything)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        count(
            &b,
            "SELECT COUNT(*) FROM memory_tombstones WHERE rid IS NOT NULL"
        )
        .await,
        1
    );

    // An edit here sends nothing.
    a.update(
        &m.id,
        Change {
            body: Some("edited here".into()),
            ..Change::default()
        },
        &Actor::User,
        "t",
        None,
    )
    .await
    .unwrap();
    assert!(a.vault_prepare(ACCOUNT, true).await.unwrap().is_empty());

    // Another computer brings the shared text back to life, and a replayed
    // pull runs everything again: this computer keeps its own note as it is.
    relay.put(VaultKind::Memory, m.id.as_str(), false, shared);
    a.vault_reset_cursor(ACCOUNT).await.unwrap();
    pull(&a, relay).await;
    let kept = a
        .get(&m.id, &crate::Access::Everything)
        .await
        .unwrap()
        .expect("still kept here");
    assert!(kept.local_only);
    assert_eq!(kept.body, "edited here");
    assert!(a.vault_prepare(ACCOUNT, true).await.unwrap().is_empty());
}

// ----- final council round, area C ------------------------------------------

/// P0-3 (opus P1-3): a note deleted while its push is out keeps its delete:
/// the ack does not erase the tombstone, and the delete goes out on the
/// revision just accepted.
#[tokio::test]
async fn an_ack_racing_a_delete_keeps_the_delete() {
    let a = machine().await;
    let relay = &mut Relay::default();
    let m = a
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Gone",
                "deleted mid-push",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    let out = a.vault_prepare(ACCOUNT, true).await.unwrap();
    assert_eq!(out.len(), 1);
    a.delete(&m.id, &Actor::User).await.unwrap();
    let acked = relay.push("dev_a", out);
    a.vault_acked(ACCOUNT, &acked).await.unwrap();
    let hash = crate::model::content_hash("Gone", "deleted mid-push");
    assert!(
        a.is_tombstoned(&hash, MemoryScopeKind::Global, "global")
            .await
            .unwrap()
    );
    let out = a.vault_prepare(ACCOUNT, true).await.unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].deleted);
    assert_eq!(out[0].base_rev, 1);
    let acked = relay.push("dev_a", out);
    assert_eq!(acked.len(), 1);
    a.vault_acked(ACCOUNT, &acked).await.unwrap();
    assert!(
        relay
            .slots
            .get(&("memory".to_owned(), m.id.as_str().to_owned()))
            .unwrap()
            .deleted
    );
}

/// P0-3: a never-synced note made local only while its first push is out
/// (no trigger fires for it) is withdrawn right after the ack.
#[tokio::test]
async fn an_ack_racing_a_local_only_flip_withdraws_the_note() {
    let a = machine().await;
    let relay = &mut Relay::default();
    let m = a
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Mine",
                "keep it here",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    let out = a.vault_prepare(ACCOUNT, true).await.unwrap();
    a.update(
        &m.id,
        Change {
            local_only: Some(true),
            ..Change::default()
        },
        &Actor::User,
        "t",
        None,
    )
    .await
    .unwrap();
    let acked = relay.push("dev_a", out);
    a.vault_acked(ACCOUNT, &acked).await.unwrap();
    let out = a.vault_prepare(ACCOUNT, true).await.unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].deleted);
    assert_eq!(out[0].base_rev, 1);
}

/// P0-4: a read on one computer (only `last_used_at` moved) never brings
/// back a note the person deleted on another, in either order.
#[tokio::test]
async fn a_read_never_undoes_a_delete_in_either_order() {
    for read_first in [true, false] {
        let (a, b) = (machine().await, machine().await);
        let relay = &mut Relay::default();
        let m = a
            .insert(
                note(
                    MemoryScopeKind::Global,
                    "global",
                    "Editor",
                    "Prefers Helix.",
                    true,
                ),
                &Actor::User,
                "t",
            )
            .await
            .unwrap();
        sync(&a, relay, "dev_a").await;
        sync(&b, relay, "dev_b").await;
        a.delete(&m.id, &Actor::User).await.unwrap();
        b.touch_used(std::slice::from_ref(&m.id)).await.unwrap();
        if read_first {
            push(&b, relay, "dev_b").await;
            push(&a, relay, "dev_a").await;
        } else {
            push(&a, relay, "dev_a").await;
            push(&b, relay, "dev_b").await;
        }
        for _ in 0..2 {
            sync(&a, relay, "dev_a").await;
            sync(&b, relay, "dev_b").await;
        }
        for store in [&a, &b] {
            assert!(
                store
                    .get(&m.id, &crate::Access::Everything)
                    .await
                    .unwrap()
                    .is_none(),
                "read_first={read_first}"
            );
        }
    }
}

/// P0-5: a live secret in a fork's project id (it names the remote) keeps
/// the record from being sealed, and neither the id nor the title shows it.
#[tokio::test]
async fn a_live_secret_in_a_fork_id_is_held_and_hidden() {
    let a = machine().await;
    let value = ["correct", "horse", "battery", "41"].join("-");
    a.set_live_secrets(Arc::new(Values(vec![value.clone()])));
    let fork = format!("{}#github.com/acme/{value}", git('a'));
    sqlx::query(
        "INSERT INTO memory_project_registry (project_id, display_name, split_by_remote, \
         created_at, updated_at) VALUES (?, ?, 1, ?, ?)",
    )
    .bind(&fork)
    .bind(format!("fork {value}"))
    .bind("2026-12-01T00:00:00.000000Z")
    .bind("2026-12-01T00:00:00.000000Z")
    .execute(a.pool())
    .await
    .unwrap();
    assert!(a.vault_prepare(ACCOUNT, true).await.unwrap().is_empty());
    let counts = a.vault_counts(Some(ACCOUNT), true).await.unwrap();
    assert_eq!(counts.held.len(), 1);
    assert_eq!(counts.held[0].reason, "secret:live_value");
    assert!(!counts.held[0].logical_id.contains(&value));
    assert!(counts.held[0].logical_id.starts_with("hidden-"));
    // The title goes through `mask_all` too.
    assert!(
        !counts.held[0].title.contains(&value),
        "{:?}",
        counts.held[0]
    );
}

/// P0-6: another account's project row is never mixed with this
/// account's record, so its private remotes never go out here.
#[tokio::test]
async fn another_accounts_project_row_never_takes_this_accounts_record() {
    let a = machine().await;
    let created = "2026-12-01T00:00:00.000000Z";
    sqlx::query(
        "INSERT INTO memory_project_registry (project_id, display_name, remotes_json, \
         created_at, updated_at) VALUES (?, 'rein', '[\"github.com/acme/private\"]', ?, ?)",
    )
    .bind(git('a'))
    .bind(created)
    .bind(created)
    .execute(a.pool())
    .await
    .unwrap();
    let relay = &mut Relay::default();
    sync(&a, relay, "dev_a").await;
    a.vault_attach(OTHER, Seed::All).await.unwrap();
    let theirs = codec::project_record(
        &git('a'),
        "rein",
        &["github.com/public/rein".to_owned()],
        &[root('a')],
        None,
        false,
        "2026-11-01T00:00:00.000000Z",
        created,
    )
    .unwrap();
    let mut other = Relay::default();
    other.put(
        VaultKind::Project,
        &git('a'),
        false,
        codec::canonical(&theirs),
    );
    let (page, next, _) = other.pull(0, 500);
    let applied = a.vault_apply(OTHER, &page, next, true).await.unwrap();
    assert_eq!(applied.skipped, 1);
    let (remotes, owner): (String, Option<String>) = sqlx::query_as(
        "SELECT remotes_json, vault_account FROM memory_project_registry WHERE project_id = ?",
    )
    .bind(git('a'))
    .fetch_one(a.pool())
    .await
    .unwrap();
    assert_eq!(remotes, "[\"github.com/acme/private\"]");
    assert_eq!(owner.as_deref(), Some(ACCOUNT));
    // A later change here waits for its own account, never this one.
    sqlx::query(
        "UPDATE memory_project_registry SET remotes_json = \
         '[\"github.com/acme/private\",\"github.com/acme/second\"]', revision = revision + 1 \
         WHERE project_id = ?",
    )
    .bind(git('a'))
    .execute(a.pool())
    .await
    .unwrap();
    assert!(a.vault_prepare(OTHER, true).await.unwrap().is_empty());
    assert_eq!(
        count(
            &a,
            "SELECT COUNT(*) FROM vault_parked WHERE kind = 'project' \
             AND account = 'https://connect.test user:u1'"
        )
        .await,
        1
    );
}

/// P0-7 (opus P2-5): a synced note moved onto a path: project and edited
/// offline keeps its private text when the other computer edits or deletes
/// it meanwhile; its withdrawal goes out.
#[tokio::test]
async fn a_note_moved_to_a_folder_project_stays_private_through_pulls() {
    for peer_deletes in [false, true] {
        let (a, b) = (machine().await, machine().await);
        let relay = &mut Relay::default();
        let m = a
            .insert(
                note(
                    MemoryScopeKind::Global,
                    "global",
                    "Notes",
                    "shared text",
                    true,
                ),
                &Actor::User,
                "t",
            )
            .await
            .unwrap();
        sync(&a, relay, "dev_a").await;
        sync(&b, relay, "dev_b").await;
        sqlx::query(
            "UPDATE memories SET scope_kind = 'project', scope_id = 'path:abc' WHERE id = ?",
        )
        .bind(m.id.as_str())
        .execute(a.pool())
        .await
        .unwrap();
        a.update(
            &m.id,
            Change {
                body: Some("private text".into()),
                ..Change::default()
            },
            &Actor::User,
            "t",
            None,
        )
        .await
        .unwrap();
        if peer_deletes {
            b.delete(&m.id, &Actor::User).await.unwrap();
        } else {
            b.update(
                &m.id,
                Change {
                    body: Some("peer text".into()),
                    ..Change::default()
                },
                &Actor::User,
                "t",
                None,
            )
            .await
            .unwrap();
        }
        sync(&b, relay, "dev_b").await;
        sync(&a, relay, "dev_a").await;
        sync(&b, relay, "dev_b").await;
        let kept = a
            .get(&m.id, &crate::Access::Everything)
            .await
            .unwrap()
            .expect("kept here");
        assert_eq!(kept.body, "private text", "peer_deletes={peer_deletes}");
        assert_eq!(kept.scope.id, "path:abc");
        assert!(
            relay
                .slots
                .get(&("memory".to_owned(), m.id.as_str().to_owned()))
                .unwrap()
                .deleted,
            "peer_deletes={peer_deletes}"
        );
        assert!(
            b.get(&m.id, &crate::Access::Everything)
                .await
                .unwrap()
                .is_none()
        );
    }
}

/// P1-12 (opus P1-2): signing in to another account and back loses no
/// waiting change, an edit made meanwhile to this account's note waits for
/// it, and a later pull merges instead of overwriting.
#[tokio::test]
async fn switching_accounts_and_back_keeps_waiting_changes() {
    let a = machine().await;
    let relay = &mut Relay::default();
    let m = a
        .insert(
            note(MemoryScopeKind::Global, "global", "First", "v1", true),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    let n = a
        .insert(
            note(MemoryScopeKind::Global, "global", "Second", "v1", true),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    let edit = |id: &MemoryId, body: &str| {
        let (a, id, body) = (a.clone(), id.clone(), body.to_owned());
        async move {
            a.update(
                &id,
                Change {
                    body: Some(body),
                    ..Change::default()
                },
                &Actor::User,
                "t",
                None,
            )
            .await
            .unwrap();
        }
    };
    edit(&m.id, "edited before the switch").await;
    a.vault_attach(OTHER, Seed::All).await.unwrap();
    assert_eq!(a.vault_counts(Some(OTHER), true).await.unwrap().waiting, 0);
    edit(&n.id, "edited while signed in elsewhere").await;
    assert!(a.vault_prepare(OTHER, true).await.unwrap().is_empty());
    assert_eq!(
        a.vault_attach(ACCOUNT, Seed::All).await.unwrap(),
        Attach::Switched { from: OTHER.into() }
    );
    // Another computer tagged the first note meanwhile.
    let key = ("memory".to_owned(), m.id.as_str().to_owned());
    let mut remote = codec::decode_memory(&relay.slots[&key].plaintext).unwrap();
    remote.tags = vec!["remote".into()];
    relay.put(
        VaultKind::Memory,
        m.id.as_str(),
        false,
        codec::canonical(&remote),
    );
    let out = a.vault_prepare(ACCOUNT, true).await.unwrap();
    let mut ids: Vec<&str> = out.iter().map(|o| o.logical_id.as_str()).collect();
    ids.sort();
    let mut expected = vec![m.id.as_str(), n.id.as_str()];
    expected.sort();
    assert_eq!(ids, expected);
    sync(&a, relay, "dev_a").await;
    let first = a
        .get(&m.id, &crate::Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.body, "edited before the switch");
    assert_eq!(first.tags, vec!["remote".to_owned()]);
    let pushed = codec::decode_memory(&relay.slots[&key].plaintext).unwrap();
    assert_eq!(pushed.body, "edited before the switch");
    assert_eq!(pushed.tags, vec!["remote".to_owned()]);
}

/// P1-14: a first revision quarantined here never blocks a clean local
/// replacement: it goes out on the quarantined revision.
#[tokio::test]
async fn a_clean_layer_replaces_a_quarantined_first_revision() {
    let a = machine().await;
    let relay = &mut Relay::default();
    let token = format!("{}{}", "ghp_", "x".repeat(36));
    let bad = codec::prompt_record(
        "global",
        &format!("Use {token} for the API."),
        true,
        false,
        "2026-12-01T00:00:00.000000Z",
    )
    .unwrap();
    relay.put(
        VaultKind::Prompt,
        &codec::prompt_logical_id("global"),
        false,
        codec::canonical(&bad),
    );
    sync(&a, relay, "dev_a").await;
    assert_eq!(
        a.vault_counts(Some(ACCOUNT), true)
            .await
            .unwrap()
            .quarantined
            .len(),
        1
    );
    LayerStore::new(a.clone())
        .put(
            &LayerId::Global,
            "Ask the team for API access.",
            true,
            0,
            "person",
            Utc::now(),
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    let slot = &relay.slots[&("prompt".to_owned(), codec::prompt_logical_id("global"))];
    assert_eq!(slot.rev, 2);
    assert_eq!(
        a.vault_counts(Some(ACCOUNT), true)
            .await
            .unwrap()
            .quarantined
            .len(),
        0
    );
}

/// P1-15 (opus P2-4), round 2 C15: a layer edit held for a secret is this
/// computer's pending edit and stays in place through a clean remote edit:
/// it is never copied into a draft (nor returned by the draft read), the
/// row learns the peer's revision, the rest of the page still applies, and
/// the edit goes out on that revision once the secret is gone.
#[tokio::test]
async fn a_held_layer_edit_stays_in_place_and_is_never_copied() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let (la, lb) = (LayerStore::new(a.clone()), LayerStore::new(b.clone()));
    la.put(&LayerId::Global, "Use pnpm.", true, 0, "person", Utc::now())
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    let value = ["correct", "horse", "battery", "41"].join("-");
    a.set_live_secrets(Arc::new(Values(vec![value.clone()])));
    let revision = la.get(&LayerId::Global).await.unwrap().unwrap().revision;
    la.put(
        &LayerId::Global,
        &format!("Use pnpm. Staging uses {value}."),
        true,
        revision,
        "person",
        Utc::now(),
    )
    .await
    .unwrap();
    assert!(a.vault_prepare(ACCOUNT, true).await.unwrap().is_empty());
    let revision = lb.get(&LayerId::Global).await.unwrap().unwrap().revision;
    lb.put(
        &LayerId::Global,
        "Use bun.",
        true,
        revision,
        "person",
        Utc::now(),
    )
    .await
    .unwrap();
    // An unrelated record on the same page.
    b.insert(
        note(MemoryScopeKind::Global, "global", "Editor", "Helix.", true),
        &Actor::User,
        "t",
    )
    .await
    .unwrap();
    sync(&b, relay, "dev_b").await;
    let peer_rev = relay.slots[&("prompt".to_owned(), codec::prompt_logical_id("global"))].rev;
    pull(&a, relay).await;
    let kept = la.get(&LayerId::Global).await.unwrap().unwrap();
    assert!(kept.body.contains(&value), "the held edit stays in place");
    assert!(a.vault_draft("global").await.unwrap().is_none());
    let copies = format!("SELECT COUNT(*) FROM prompt_layer_drafts WHERE body LIKE '%{value}%'");
    assert_eq!(count(&a, &copies).await, 0);
    assert_eq!(
        count(
            &a,
            "SELECT sync_rev FROM prompt_layers WHERE layer_id = 'global'"
        )
        .await,
        i64::try_from(peer_rev).unwrap()
    );
    assert_eq!(notes_titled(&a, "Editor").await, 1, "the page applied");
    assert_eq!(a.vault_cursor(ACCOUNT).await.unwrap(), relay.seq);
    // The secret removed (round 3, N4 / opus P2-3): the edit is merged with
    // the peer's on the base it was made on, like any pending edit. Both
    // changed the prose, so the peer's text stays in use, this computer's
    // is the draft, and nothing goes out over the peer's edit.
    let revision = la.get(&LayerId::Global).await.unwrap().unwrap().revision;
    la.put(
        &LayerId::Global,
        "Use pnpm. Ask for staging access.",
        true,
        revision,
        "person",
        Utc::now(),
    )
    .await
    .unwrap();
    let stale = relay.stale;
    sync(&a, relay, "dev_a").await;
    assert_eq!(relay.stale, stale);
    let slot = &relay.slots[&("prompt".to_owned(), codec::prompt_logical_id("global"))];
    assert_eq!(slot.rev, peer_rev, "nothing went over the peer's edit");
    assert_eq!(
        codec::decode_prompt(&slot.plaintext).unwrap().body,
        "Use bun."
    );
    assert_eq!(
        la.get(&LayerId::Global).await.unwrap().unwrap().body,
        "Use bun."
    );
    assert_eq!(
        a.vault_draft("global").await.unwrap().unwrap().body,
        "Use pnpm. Ask for staging access."
    );
    assert_eq!(count(&a, "SELECT COUNT(*) FROM vault_unmerged").await, 0);
    assert_eq!(count(&a, "SELECT COUNT(*) FROM vault_held").await, 0);
    assert_eq!(waiting(&a).await, 0);
}

/// Round 3 N4: an edit held for a secret is saved again without it, and the
/// other computer's edit arrives before the push. The hold is obsolete: the
/// clean edit merges like any pending edit, so the other computer's text
/// stays in use and this computer's is offered as the draft; nothing is
/// pushed over it.
#[tokio::test]
async fn a_cleaned_held_layer_edit_goes_through_conflict_review() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let (la, lb) = (LayerStore::new(a.clone()), LayerStore::new(b.clone()));
    la.put(&LayerId::Global, "Use pnpm.", true, 0, "person", Utc::now())
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    let value = ["correct", "horse", "battery", "45"].join("-");
    a.set_live_secrets(Arc::new(Values(vec![value.clone()])));
    let revision = la.get(&LayerId::Global).await.unwrap().unwrap().revision;
    la.put(
        &LayerId::Global,
        &format!("Use pnpm. Staging uses {value}."),
        true,
        revision,
        "person",
        Utc::now(),
    )
    .await
    .unwrap();
    assert!(a.vault_prepare(ACCOUNT, true).await.unwrap().is_empty());
    assert_eq!(count(&a, "SELECT COUNT(*) FROM vault_held").await, 1);
    // The person removes the value; the hold is now obsolete.
    let revision = la.get(&LayerId::Global).await.unwrap().unwrap().revision;
    la.put(
        &LayerId::Global,
        "Use pnpm. Ask ops for staging.",
        true,
        revision,
        "person",
        Utc::now(),
    )
    .await
    .unwrap();
    let revision = lb.get(&LayerId::Global).await.unwrap().unwrap().revision;
    lb.put(
        &LayerId::Global,
        "Use bun.",
        true,
        revision,
        "person",
        Utc::now(),
    )
    .await
    .unwrap();
    sync(&b, relay, "dev_b").await;
    let key = ("prompt".to_owned(), codec::prompt_logical_id("global"));
    let peer_rev = relay.slots[&key].rev;
    // Pull before push, as the worker runs a round.
    sync(&a, relay, "dev_a").await;
    assert_eq!(relay.slots[&key].rev, peer_rev, "never pushed over Y");
    assert_eq!(
        codec::decode_prompt(&relay.slots[&key].plaintext)
            .unwrap()
            .body,
        "Use bun."
    );
    assert_eq!(
        la.get(&LayerId::Global).await.unwrap().unwrap().body,
        "Use bun."
    );
    assert_eq!(
        a.vault_draft("global").await.unwrap().unwrap().body,
        "Use pnpm. Ask ops for staging."
    );
    assert_eq!(count(&a, "SELECT COUNT(*) FROM vault_held").await, 0);
}

async fn notes_titled(store: &MemoryStore, title: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM memories WHERE title = ? AND proposal_json IS NULL")
        .bind(title)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

/// Round 2 C15: two people's edits of one note while this computer's edit
/// is held for a secret (it became a live value after it was saved). The
/// pull never writes the held text anywhere new and never aborts its page:
/// the held note stays as it was, the other computer's text waits in Needs
/// review, and an unrelated note on the same page arrives.
#[tokio::test]
async fn a_held_note_edit_never_stalls_or_copies_through_a_pull() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let m = a
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Staging",
                "Ask ops.",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    let value = ["correct", "horse", "battery", "42"].join("-");
    a.update(
        &m.id,
        Change {
            body: Some(format!("Staging uses {value}.")),
            ..Change::default()
        },
        &Actor::User,
        "t",
        None,
    )
    .await
    .unwrap();
    // The value becomes a live secret after it was saved: the edit is held.
    a.set_live_secrets(Arc::new(Values(vec![value.clone()])));
    assert!(a.vault_prepare(ACCOUNT, true).await.unwrap().is_empty());
    assert_eq!(
        a.vault_counts(Some(ACCOUNT), true)
            .await
            .unwrap()
            .held
            .len(),
        1
    );
    b.update(
        &m.id,
        Change {
            body: Some("Staging needs a VPN.".into()),
            ..Change::default()
        },
        &Actor::User,
        "t",
        None,
    )
    .await
    .unwrap();
    b.insert(
        note(MemoryScopeKind::Global, "global", "Editor", "Helix.", true),
        &Actor::User,
        "t",
    )
    .await
    .unwrap();
    sync(&b, relay, "dev_b").await;
    pull(&a, relay).await;
    let kept = a
        .get(&m.id, &crate::Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert!(kept.body.contains(&value), "the held edit stays in place");
    let copies = format!("SELECT COUNT(*) FROM memories WHERE body LIKE '%{value}%'");
    assert_eq!(count(&a, &copies).await, 1, "never copied");
    assert_eq!(
        count(
            &a,
            "SELECT COUNT(*) FROM memories WHERE proposal_json IS NOT NULL \
             AND body = 'Staging needs a VPN.'"
        )
        .await,
        1,
        "the other computer's text waits for review"
    );
    assert_eq!(notes_titled(&a, "Editor").await, 1, "the page applied");
    assert_eq!(a.vault_cursor(ACCOUNT).await.unwrap(), relay.seq);
    assert_eq!(count(&a, "SELECT COUNT(*) FROM vault_bad").await, 0);
    assert_eq!(
        a.vault_counts(Some(ACCOUNT), true)
            .await
            .unwrap()
            .held
            .len(),
        1
    );
}

/// Round 2 C15: a record that cannot be written here is undone alone and
/// set aside; the rest of its page and the cursor still commit, so one
/// record never stalls every later round.
#[tokio::test]
async fn one_record_that_cannot_be_written_never_aborts_its_page() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    for title in ["Broken", "Fine"] {
        b.insert(
            note(MemoryScopeKind::Global, "global", title, "text", true),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    }
    sync(&b, relay, "dev_b").await;
    sqlx::query(
        "CREATE TRIGGER test_refuses_broken BEFORE INSERT ON memories \
         WHEN new.title = 'Broken' BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .execute(a.pool())
    .await
    .unwrap();
    let after = a.vault_cursor(ACCOUNT).await.unwrap();
    let (page, next, _) = relay.pull(after, 500);
    let applied = a.vault_apply(ACCOUNT, &page, next, true).await.unwrap();
    assert_eq!(applied.bad, 1);
    assert_eq!(applied.applied, 1);
    assert_eq!(notes_titled(&a, "Fine").await, 1);
    assert_eq!(notes_titled(&a, "Broken").await, 0);
    assert_eq!(a.vault_cursor(ACCOUNT).await.unwrap(), next);
    assert_eq!(count(&a, "SELECT COUNT(*) FROM vault_bad").await, 1);
}

/// Opus P1-4: a pulled change of only `last_used_at` writes no revision,
/// so the note's own author is never taken for another lineage.
#[tokio::test]
async fn a_pulled_read_writes_no_revision() {
    let (a, b) = (machine().await, machine().await);
    let relay = &mut Relay::default();
    let m = a
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Editor",
                "Prefers Helix.",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    sync(&a, relay, "dev_a").await;
    sync(&b, relay, "dev_b").await;
    let revisions = format!(
        "SELECT COUNT(*) FROM memory_revisions WHERE memory_id = '{}'",
        m.id.as_str()
    );
    let revision = format!(
        "SELECT revision FROM memories WHERE id = '{}'",
        m.id.as_str()
    );
    let (rows_before, revision_before) = (count(&a, &revisions).await, count(&a, &revision).await);
    b.touch_used(std::slice::from_ref(&m.id)).await.unwrap();
    sync(&b, relay, "dev_b").await;
    sync(&a, relay, "dev_a").await;
    assert_eq!(count(&a, &revisions).await, rows_before);
    assert_eq!(count(&a, &revision).await, revision_before);
    let used: Option<String> = sqlx::query_scalar("SELECT last_used_at FROM memories WHERE id = ?")
        .bind(m.id.as_str())
        .fetch_one(a.pool())
        .await
        .unwrap();
    assert!(used.is_some());
}

/// P1-11 (opus P2-7): a round with memory off is remembered in memory.db,
/// so turning it on after a restart still pulls the skipped notes again.
#[tokio::test]
async fn memory_turned_on_is_noticed_across_restarts() {
    let a = machine().await;
    assert!(!a.vault_memory_seen(ACCOUNT, true).await.unwrap());
    assert!(!a.vault_memory_seen(ACCOUNT, false).await.unwrap());
    assert!(!a.vault_memory_seen(ACCOUNT, false).await.unwrap());
    // Only memory.db holds it: any handle sees it.
    assert!(a.clone().vault_memory_seen(ACCOUNT, true).await.unwrap());
    assert!(!a.vault_memory_seen(ACCOUNT, true).await.unwrap());
    assert!(!a.vault_memory_seen(OTHER, true).await.unwrap());
}

/// B13: a pull whose only record is a note's newer version quarantined
/// moves the content generation, so a block prepared with the note before
/// the pull is not sent. No model search finds the note then (the person's
/// does), and a clean successor brings it back, moving the generation again.
#[tokio::test]
async fn a_quarantine_only_pull_invalidates_prepared_blocks() {
    let a = machine().await;
    let m = a
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Deploy steps",
                "Deploy with make ship.",
                true,
            ),
            &Actor::User,
            "t",
        )
        .await
        .unwrap();
    let relay = &mut Relay::default();
    sync(&a, relay, "dev_a").await;
    let everything = crate::Access::Everything;
    let filter = rein_protocol::MemoryFilter::default();
    async fn model_hits(store: &MemoryStore) -> usize {
        crate::retrieve::agent_search(
            store,
            &crate::Access::Everything,
            "deploy steps",
            &rein_protocol::MemoryFilter::default(),
            10,
        )
        .await
        .unwrap()
        .len()
    }
    assert_eq!(model_hits(&a).await, 1);

    // A block is prepared with the note, then a page holding only its
    // quarantined successor is applied.
    let prepared_at = a.generation();
    let token = format!("{}{}", "ghp_", "x".repeat(36));
    let mut held = crate::vault_merge::tests_support::record(m.id.as_str(), "Deploy steps", "x");
    held.body = format!("Deploy with {token}.");
    relay.put(
        VaultKind::Memory,
        m.id.as_str(),
        false,
        codec::canonical(&held),
    );
    pull(&a, relay).await;
    assert_eq!(
        count(
            &a,
            "SELECT COUNT(*) FROM memories WHERE sync_state = 'quarantined'"
        )
        .await,
        1
    );
    assert_ne!(
        a.generation(),
        prepared_at,
        "the block prepared with the note is no longer sent"
    );
    assert!(
        a.quarantined_among(std::slice::from_ref(&m.id))
            .await
            .unwrap()
            .contains(&m.id)
    );
    assert_eq!(model_hits(&a).await, 0, "no model search finds it");
    let person = crate::retrieve::search(&a, &everything, "deploy steps", &filter, 10)
        .await
        .unwrap();
    assert_eq!(person.len(), 1, "the person's Memory page still lists it");

    // A clean successor ends the quarantine.
    let quarantined_at = a.generation();
    let clean = crate::vault_merge::tests_support::record(
        m.id.as_str(),
        "Deploy steps",
        "Deploy with make release.",
    );
    relay.put(
        VaultKind::Memory,
        m.id.as_str(),
        false,
        codec::canonical(&clean),
    );
    pull(&a, relay).await;
    assert_ne!(a.generation(), quarantined_at);
    assert!(
        a.quarantined_among(std::slice::from_ref(&m.id))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(model_hits(&a).await, 1, "a model finds it again");
}

// ----- final council round 2, area C ----------------------------------------

/// One sync as `account` against that account's relay.
async fn sync_as(store: &MemoryStore, relay: &mut Relay, device: &str, account: &str) {
    for _ in 0..8 {
        loop {
            let after = store.vault_cursor(account).await.unwrap();
            let (page, next, more) = relay.pull(after, 500);
            store.vault_apply(account, &page, next, true).await.unwrap();
            if !more {
                break;
            }
        }
        let out = store.vault_prepare(account, true).await.unwrap();
        if out.is_empty() {
            return;
        }
        let acked = relay.push(device, out);
        store.vault_acked(account, &acked).await.unwrap();
    }
    panic!("sync never settled");
}

fn layer_record(body: &str) -> Vec<u8> {
    codec::canonical(
        &codec::prompt_record("global", body, true, false, "2026-12-01T00:00:00.000000Z").unwrap(),
    )
}

async fn keep_test_draft(store: &MemoryStore, body: &str, rev: u64) {
    let incoming = Incoming {
        kind: VaultKind::Prompt,
        rid: codec::prompt_logical_id("global"),
        rev,
        deleted: false,
        author_device: "dev_b".into(),
        opened: Ok(Vec::new()),
    };
    let mut tx = store.begin_write().await.unwrap();
    keep_draft(
        &mut tx,
        ACCOUNT,
        "global",
        DraftText {
            body,
            inherit_global: true,
        },
        &incoming,
    )
    .await
    .unwrap();
    tx.commit_bookkeeping().await.unwrap();
}

/// Round 2 A4: a draft is named by its own id, never by the relay revision
/// it was kept at (a vault reset or another account repeats that number).
/// "Use mine" and "Keep theirs" act only on the draft and the head shown,
/// checked in the write that acts.
#[tokio::test]
async fn a_draft_is_named_by_its_own_id_never_a_relay_revision() {
    let a = machine().await;
    let la = LayerStore::new(a.clone());
    la.put(&LayerId::Global, "Theirs.", true, 0, "person", Utc::now())
        .await
        .unwrap();
    keep_test_draft(&a, "Mine, first.", 7).await;
    let first = a.vault_draft("global").await.unwrap().unwrap();
    // The same relay revision again (a reset vault): another draft.
    keep_test_draft(&a, "Mine, second.", 7).await;
    let second = a.vault_draft("global").await.unwrap().unwrap();
    assert_eq!(first.peer_rev, second.peer_rev);
    assert_ne!(first.draft_id, second.draft_id);
    // "Use mine" on the draft shown first saves nothing.
    let outcome = la
        .put_draft(
            &LayerId::Global,
            &first.body,
            true,
            1,
            "person",
            Utc::now(),
            first.draft_id,
        )
        .await
        .unwrap();
    assert!(matches!(outcome, PutOutcome::Stale(_)));
    assert_eq!(
        la.get(&LayerId::Global).await.unwrap().unwrap().body,
        "Theirs."
    );
    // "Keep theirs" against a head the person did not see forgets nothing.
    assert!(
        !a.vault_discard_draft("global", second.draft_id, 2)
            .await
            .unwrap()
    );
    assert!(
        !a.vault_discard_draft("global", first.draft_id, 1)
            .await
            .unwrap()
    );
    assert_eq!(
        a.vault_draft("global").await.unwrap().unwrap().draft_id,
        second.draft_id
    );
    // The pair shown: saved, and that draft is gone in the same write.
    let outcome = la
        .put_draft(
            &LayerId::Global,
            &second.body,
            true,
            1,
            "person",
            Utc::now(),
            second.draft_id,
        )
        .await
        .unwrap();
    assert!(matches!(outcome, PutOutcome::Saved(_)));
    assert_eq!(
        la.get(&LayerId::Global).await.unwrap().unwrap().body,
        "Mine, second."
    );
    assert!(a.vault_draft("global").await.unwrap().is_none());
    // A draft discarded meanwhile: "Use mine" on it saves nothing.
    keep_test_draft(&a, "Mine, third.", 8).await;
    let third = a.vault_draft("global").await.unwrap().unwrap();
    assert!(
        a.vault_discard_draft("global", third.draft_id, 2)
            .await
            .unwrap()
    );
    let outcome = la
        .put_draft(
            &LayerId::Global,
            &third.body,
            true,
            2,
            "person",
            Utc::now(),
            third.draft_id,
        )
        .await
        .unwrap();
    assert!(matches!(outcome, PutOutcome::Stale(_)));
}

/// Round 2 C15: a draft never stores or returns something the secret check
/// flags.
#[tokio::test]
async fn a_draft_never_holds_a_secret() {
    let a = machine().await;
    let value = ["correct", "horse", "battery", "43"].join("-");
    a.set_live_secrets(Arc::new(Values(vec![value.clone()])));
    keep_test_draft(&a, &format!("Staging uses {value}."), 3).await;
    let copies = format!("SELECT COUNT(*) FROM prompt_layer_drafts WHERE body LIKE '%{value}%'");
    assert_eq!(count(&a, &copies).await, 0);
    let draft = a.vault_draft("global").await.unwrap().unwrap();
    assert!(!draft.body.contains(&value));
}

/// Round 2 C12 (opus C P1-2): A → B → A with a global layer on both
/// accounts and an unsent edit on A. B's pull replaces the shared row
/// without taking A's edit as its draft; signing in to A again puts the
/// edit back on A's base, and it goes out to A's vault only.
#[tokio::test]
async fn a_parked_layer_survives_another_accounts_layer() {
    let a = machine().await;
    let la = LayerStore::new(a.clone());
    let (relay_a, relay_b) = (&mut Relay::default(), &mut Relay::default());
    la.put(&LayerId::Global, "A0.", true, 0, "person", Utc::now())
        .await
        .unwrap();
    sync_as(&a, relay_a, "dev_a", ACCOUNT).await;
    relay_b.put(
        VaultKind::Prompt,
        &codec::prompt_logical_id("global"),
        false,
        layer_record("B0."),
    );
    let revision = la.get(&LayerId::Global).await.unwrap().unwrap().revision;
    la.put(&LayerId::Global, "X.", true, revision, "person", Utc::now())
        .await
        .unwrap();
    assert!(matches!(
        a.vault_attach(OTHER, Seed::All).await.unwrap(),
        Attach::Switched { .. }
    ));
    sync_as(&a, relay_b, "dev_a", OTHER).await;
    assert_eq!(la.get(&LayerId::Global).await.unwrap().unwrap().body, "B0.");
    assert_eq!(
        count(&a, "SELECT COUNT(*) FROM prompt_layer_drafts").await,
        0
    );
    let key = ("prompt".to_owned(), codec::prompt_logical_id("global"));
    assert_eq!(relay_b.slots[&key].rev, 1, "nothing of A's went to B");
    assert!(matches!(
        a.vault_attach(ACCOUNT, Seed::All).await.unwrap(),
        Attach::Switched { .. }
    ));
    assert_eq!(la.get(&LayerId::Global).await.unwrap().unwrap().body, "X.");
    let stale = relay_a.stale;
    sync_as(&a, relay_a, "dev_a", ACCOUNT).await;
    assert_eq!(relay_a.stale, stale, "on A's base revision");
    assert_eq!(relay_a.slots[&key].rev, 2);
    assert_eq!(
        codec::decode_prompt(&relay_a.slots[&key].plaintext)
            .unwrap()
            .body,
        "X."
    );
    assert_eq!(la.get(&LayerId::Global).await.unwrap().unwrap().body, "X.");
    assert_eq!(relay_b.slots[&key].rev, 1);
    // And B again: B's text comes back from B's vault, A's stays in A's.
    a.vault_attach(OTHER, Seed::All).await.unwrap();
    sync_as(&a, relay_b, "dev_a", OTHER).await;
    assert_eq!(la.get(&LayerId::Global).await.unwrap().unwrap().body, "B0.");
    assert_eq!(relay_b.slots[&key].rev, 1);
}

/// Round 2 C12/C15: another account's unsent layer edit that holds a secret
/// is the only copy of it: this account's record waits instead of replacing
/// it, and the held text is never copied.
#[tokio::test]
async fn a_held_layer_of_another_account_is_never_replaced() {
    let a = machine().await;
    let la = LayerStore::new(a.clone());
    let (relay_a, relay_b) = (&mut Relay::default(), &mut Relay::default());
    la.put(&LayerId::Global, "A0.", true, 0, "person", Utc::now())
        .await
        .unwrap();
    sync_as(&a, relay_a, "dev_a", ACCOUNT).await;
    let value = ["correct", "horse", "battery", "44"].join("-");
    a.set_live_secrets(Arc::new(Values(vec![value.clone()])));
    let revision = la.get(&LayerId::Global).await.unwrap().unwrap().revision;
    la.put(
        &LayerId::Global,
        &format!("A0. Staging uses {value}."),
        true,
        revision,
        "person",
        Utc::now(),
    )
    .await
    .unwrap();
    assert!(a.vault_prepare(ACCOUNT, true).await.unwrap().is_empty());
    a.vault_attach(OTHER, Seed::All).await.unwrap();
    relay_b.put(
        VaultKind::Prompt,
        &codec::prompt_logical_id("global"),
        false,
        layer_record("B0."),
    );
    sync_as(&a, relay_b, "dev_a", OTHER).await;
    assert!(
        la.get(&LayerId::Global)
            .await
            .unwrap()
            .unwrap()
            .body
            .contains(&value)
    );
    let copies = format!(
        "SELECT (SELECT COUNT(*) FROM prompt_layer_drafts WHERE body LIKE '%{value}%') \
         + (SELECT COUNT(*) FROM vault_parked WHERE payload_json LIKE '%{value}%')"
    );
    assert_eq!(count(&a, &copies).await, 0);
}

/// Round 2 C6: another account's project owns a root of this account's
/// record (a different first key, the histories merged): the record waits.
/// No winner is chosen across accounts, the other account's row is not
/// touched, and nothing names it in this account's records. Copying the
/// memory into this account applies the record.
#[tokio::test]
async fn a_shared_root_never_mixes_two_accounts_projects() {
    let a = machine().await;
    let (relay_a, relay_b) = (&mut Relay::default(), &mut Relay::default());
    let older = "2026-11-01T00:00:00.000000Z";
    sqlx::query(
        "INSERT INTO memory_project_registry (project_id, display_name, remotes_json, \
         created_at, updated_at) VALUES (?, 'rein', '[\"github.com/acme/private\"]', ?, ?)",
    )
    .bind(git('a'))
    .bind(older)
    .bind(older)
    .execute(a.pool())
    .await
    .unwrap();
    sqlx::query("INSERT INTO memory_project_roots (root, project_id) VALUES (?, ?)")
        .bind(root('a'))
        .bind(git('a'))
        .execute(a.pool())
        .await
        .unwrap();
    sync_as(&a, relay_a, "dev_a", ACCOUNT).await;
    let revision_before = count(
        &a,
        &format!(
            "SELECT revision FROM memory_project_registry WHERE project_id = '{}'",
            git('a')
        ),
    )
    .await;
    a.vault_attach(OTHER, Seed::All).await.unwrap();
    let theirs = codec::project_record(
        &git('f'),
        "rein",
        &["github.com/public/rein".to_owned()],
        &[root('a'), root('f')],
        None,
        false,
        "2026-12-01T00:00:00.000000Z",
        "2026-12-01T00:00:00.000000Z",
    )
    .unwrap();
    relay_b.put(
        VaultKind::Project,
        &git('f'),
        false,
        codec::canonical(&theirs),
    );
    sync_as(&a, relay_b, "dev_a", OTHER).await;
    let (merged, owner): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT merged_into, vault_account FROM memory_project_registry WHERE project_id = ?",
    )
    .bind(git('a'))
    .fetch_one(a.pool())
    .await
    .unwrap();
    assert_eq!(merged, None, "never an alias of another account's project");
    assert_eq!(owner.as_deref(), Some(ACCOUNT));
    assert_eq!(
        count(
            &a,
            &format!(
                "SELECT revision FROM memory_project_registry WHERE project_id = '{}'",
                git('a')
            )
        )
        .await,
        revision_before
    );
    assert_eq!(
        count(
            &a,
            &format!(
                "SELECT COUNT(*) FROM memory_project_registry WHERE project_id = '{}'",
                git('f')
            )
        )
        .await,
        0,
        "deferred"
    );
    assert_eq!(count(&a, "SELECT COUNT(*) FROM vault_parked").await, 0);
    assert_eq!(
        count(&a, "SELECT COUNT(*) FROM vault_bad").await,
        0,
        "deferred, not refused"
    );
    // B's vault holds only B's record, unchanged.
    assert_eq!(relay_b.slots.len(), 1);
    assert_eq!(relay_b.slots[&("project".to_owned(), git('f'))].rev, 1);
    // Copied in: the record applies here, among this account's projects.
    a.vault_copy_into(OTHER, Seed::All).await.unwrap();
    sync_as(&a, relay_b, "dev_a", OTHER).await;
    let merged: Option<String> =
        sqlx::query_scalar("SELECT merged_into FROM memory_project_registry WHERE project_id = ?")
            .bind(git('f'))
            .fetch_one(a.pool())
            .await
            .unwrap();
    assert_eq!(merged, Some(git('a')));
}

/// Round 2 C11: the memory-off marker is consumed in the transaction that
/// seeds the notes and moves the cursor back, so the replay it asks for is
/// never lost; a key not replayed with yet replays once, across handles.
#[tokio::test]
async fn replay_requests_are_consumed_with_the_cursor_reset() {
    let a = machine().await;
    sqlx::query("INSERT INTO vault_cursor (account, last_seq, max_seen_seq) VALUES (?, 9, 9)")
        .bind(ACCOUNT)
        .execute(a.pool())
        .await
        .unwrap();
    assert!(!a.vault_memory_seen(ACCOUNT, false).await.unwrap());
    assert_eq!(a.vault_cursor(ACCOUNT).await.unwrap(), 9);
    assert!(a.vault_memory_seen(ACCOUNT, true).await.unwrap());
    assert_eq!(
        a.vault_cursor(ACCOUNT).await.unwrap(),
        0,
        "in the same write"
    );
    let marker =
        format!("SELECT COUNT(*) FROM memory_meta WHERE key = 'vault_memory_off {ACCOUNT}'");
    assert_eq!(count(&a, &marker).await, 0);
    // Keys: the first ring replays, the same ring does not, a new key does.
    sqlx::query("UPDATE vault_cursor SET last_seq = 9 WHERE account = ?")
        .bind(ACCOUNT)
        .execute(a.pool())
        .await
        .unwrap();
    let one = vec!["k1".to_owned()];
    assert!(a.vault_keys_seen(ACCOUNT, &one).await.unwrap());
    assert_eq!(a.vault_cursor(ACCOUNT).await.unwrap(), 0);
    sqlx::query("UPDATE vault_cursor SET last_seq = 9 WHERE account = ?")
        .bind(ACCOUNT)
        .execute(a.pool())
        .await
        .unwrap();
    assert!(!a.clone().vault_keys_seen(ACCOUNT, &one).await.unwrap());
    assert_eq!(a.vault_cursor(ACCOUNT).await.unwrap(), 9);
    let two = vec!["k2".to_owned(), "k1".to_owned()];
    assert!(a.vault_keys_seen(ACCOUNT, &two).await.unwrap());
    assert_eq!(a.vault_cursor(ACCOUNT).await.unwrap(), 0);
    assert!(!a.vault_keys_seen(OTHER, &[]).await.unwrap());
}

async fn set_layer_owner(store: &MemoryStore, owner: Option<&str>) {
    sqlx::query("UPDATE prompt_layers SET vault_account = ? WHERE layer_id = 'global'")
        .bind(owner)
        .execute(store.pool())
        .await
        .unwrap();
}

/// Round 3 N1: a draft is decided on only while the layer it competes with
/// is the signed-in account's. While another account's row occupies the
/// slot (its pull replaced the shared row and this account's first pull has
/// not come back yet), the draft is not shown, "Use mine" saves nothing over
/// that row (it would be queued for the other account's vault), and "Keep
/// theirs" forgets nothing; once the row is this account's again, it is.
#[tokio::test]
async fn a_draft_is_never_decided_over_another_accounts_layer() {
    let a = machine().await;
    let la = LayerStore::new(a.clone());
    la.put(&LayerId::Global, "Theirs.", true, 0, "person", Utc::now())
        .await
        .unwrap();
    keep_test_draft(&a, "Mine.", 3).await;
    let shown = a.vault_draft("global").await.unwrap().unwrap();
    set_layer_owner(&a, Some(OTHER)).await;
    assert!(a.vault_draft("global").await.unwrap().is_none());
    let outcome = la
        .put_draft(
            &LayerId::Global,
            &shown.body,
            true,
            1,
            "person",
            Utc::now(),
            shown.draft_id,
        )
        .await
        .unwrap();
    assert!(matches!(outcome, PutOutcome::Stale(_)));
    assert_eq!(
        la.get(&LayerId::Global).await.unwrap().unwrap().body,
        "Theirs."
    );
    assert!(
        !a.vault_discard_draft("global", shown.draft_id, 1)
            .await
            .unwrap()
    );
    assert_eq!(
        count(&a, "SELECT COUNT(*) FROM prompt_layer_drafts").await,
        1
    );
    assert_eq!(count(&a, "SELECT COUNT(*) FROM vault_parked").await, 0);
    // This account's row again: the same draft is decided on.
    set_layer_owner(&a, Some(ACCOUNT)).await;
    let again = a.vault_draft("global").await.unwrap().unwrap();
    assert_eq!(again.draft_id, shown.draft_id);
    let outcome = la
        .put_draft(
            &LayerId::Global,
            &again.body,
            true,
            1,
            "person",
            Utc::now(),
            again.draft_id,
        )
        .await
        .unwrap();
    assert!(matches!(outcome, PutOutcome::Saved(_)));
    assert_eq!(
        la.get(&LayerId::Global).await.unwrap().unwrap().body,
        "Mine."
    );
}

/// Round 3 N2: a value registered after a draft was shown masks the text the
/// draft read returns, under the same draft id. "Use mine" checks the stored
/// draft in its write transaction: refused by kind, nothing saved, the real
/// draft kept (never replaced by its masked display text).
#[tokio::test]
async fn use_mine_never_saves_a_draft_masked_after_it_was_shown() {
    let a = machine().await;
    let la = LayerStore::new(a.clone());
    la.put(&LayerId::Global, "Theirs.", true, 0, "person", Utc::now())
        .await
        .unwrap();
    let value = ["correct", "horse", "battery", "46"].join("-");
    let mine_text = format!("Mine: staging uses {value}.");
    keep_test_draft(&a, &mine_text, 3).await;
    let shown = a.vault_draft("global").await.unwrap().unwrap();
    assert_eq!(shown.body, mine_text);
    a.set_live_secrets(Arc::new(Values(vec![value.clone()])));
    let masked = a.vault_draft("global").await.unwrap().unwrap();
    assert_eq!(masked.draft_id, shown.draft_id);
    assert!(!masked.body.contains(&value));
    let history = "SELECT COUNT(*) FROM prompt_layer_revisions WHERE layer_id = 'global'";
    let revisions = count(&a, history).await;
    // What the handler sends: the display text it read again.
    let outcome = la
        .put_draft(
            &LayerId::Global,
            &masked.body,
            true,
            1,
            "person",
            Utc::now(),
            masked.draft_id,
        )
        .await
        .unwrap();
    assert_eq!(outcome, PutOutcome::Held(SecretKind::LiveValue));
    assert_eq!(
        la.get(&LayerId::Global).await.unwrap().unwrap().body,
        "Theirs."
    );
    assert_eq!(count(&a, history).await, revisions);
    let kept: String = sqlx::query_scalar("SELECT body FROM prompt_layer_drafts")
        .fetch_one(a.pool())
        .await
        .unwrap();
    assert_eq!(kept, mine_text, "the real draft is kept");
}

/// Round 3 N3: a layer edit parked clean under A, a value in it registered
/// while B is signed in. Signing in to A again writes nothing of it (no
/// layer row, revision or draft gains the value) and lists it as held; A's
/// own record still arrives. Once the value is no longer secret, the parked
/// edit comes back as A's pending edit and goes out on A's revision.
#[tokio::test]
async fn a_parked_layer_holding_a_new_secret_stays_parked() {
    let a = machine().await;
    let la = LayerStore::new(a.clone());
    let (relay_a, relay_b) = (&mut Relay::default(), &mut Relay::default());
    la.put(&LayerId::Global, "A0.", true, 0, "person", Utc::now())
        .await
        .unwrap();
    sync_as(&a, relay_a, "dev_a", ACCOUNT).await;
    relay_b.put(
        VaultKind::Prompt,
        &codec::prompt_logical_id("global"),
        false,
        layer_record("B0."),
    );
    let value = ["correct", "horse", "battery", "47"].join("-");
    let parked_text = format!("A0. Staging uses {value}.");
    let revision = la.get(&LayerId::Global).await.unwrap().unwrap().revision;
    la.put(
        &LayerId::Global,
        &parked_text,
        true,
        revision,
        "person",
        Utc::now(),
    )
    .await
    .unwrap();
    a.vault_attach(OTHER, Seed::All).await.unwrap();
    sync_as(&a, relay_b, "dev_a", OTHER).await;
    assert_eq!(la.get(&LayerId::Global).await.unwrap().unwrap().body, "B0.");
    let parked = format!("SELECT COUNT(*) FROM vault_parked WHERE payload_json LIKE '%{value}%'");
    assert_eq!(count(&a, &parked).await, 1);
    a.set_live_secrets(Arc::new(Values(vec![value.clone()])));
    let copies = format!(
        "SELECT (SELECT COUNT(*) FROM prompt_layers WHERE body LIKE '%{value}%') \
         + (SELECT COUNT(*) FROM prompt_layer_revisions WHERE body LIKE '%{value}%') \
         + (SELECT COUNT(*) FROM prompt_layer_drafts WHERE body LIKE '%{value}%')"
    );
    // The one revision the person saved before it was parked.
    let before = count(&a, &copies).await;
    a.vault_attach(ACCOUNT, Seed::All).await.unwrap();
    sync_as(&a, relay_a, "dev_a", ACCOUNT).await;
    assert_eq!(count(&a, &copies).await, before, "no new copy");
    assert_eq!(count(&a, &parked).await, 1, "kept parked");
    assert_eq!(la.get(&LayerId::Global).await.unwrap().unwrap().body, "A0.");
    let key = ("prompt".to_owned(), codec::prompt_logical_id("global"));
    assert_eq!(relay_a.slots[&key].rev, 1, "nothing pushed");
    let held = a.vault_counts(Some(ACCOUNT), true).await.unwrap().held;
    assert!(
        held.iter()
            .any(|item| item.kind == VaultKind::Prompt && item.logical_id == "global")
    );
    // The value is no longer secret: the next round brings the edit back on
    // A's revision.
    a.set_live_secrets(Arc::new(Values(Vec::new())));
    let stale = relay_a.stale;
    sync_as(&a, relay_a, "dev_a", ACCOUNT).await;
    assert_eq!(relay_a.stale, stale);
    assert_eq!(relay_a.slots[&key].rev, 2);
    assert_eq!(
        codec::decode_prompt(&relay_a.slots[&key].plaintext)
            .unwrap()
            .body,
        parked_text
    );
    assert_eq!(count(&a, "SELECT COUNT(*) FROM vault_parked").await, 0);
}

async fn project_row(store: &MemoryStore, id: &str) -> (String, i64) {
    sqlx::query_as(
        "SELECT remotes_json, revision FROM memory_project_registry WHERE project_id = ?",
    )
    .bind(id)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

/// Round 3 C6: a checkout of A's repository opened while B is signed in,
/// with B's own private remote and a second root: the resolver plans over
/// B's projects only, so A's row gains no remote, root or revision, nothing
/// is queued, and signing in to A again sends nothing of B's to A's vault.
#[tokio::test]
async fn a_checkout_seen_on_another_account_never_writes_the_first_accounts_project() {
    use crate::project::Sighting;
    let a = machine().await;
    let (relay_a, relay_b) = (&mut Relay::default(), &mut Relay::default());
    let roots = [root('a')];
    let key = a
        .assign_project(&Sighting {
            anchor: "anchor-a",
            roots: &roots,
            remote: Some("github.com/acme/private"),
            display_name: "rein",
        })
        .await
        .unwrap();
    assert_eq!(key, git('a'));
    sync_as(&a, relay_a, "dev_a", ACCOUNT).await;
    let project = ("project".to_owned(), git('a'));
    let pushed = relay_a.slots[&project].rev;
    let before = project_row(&a, &git('a')).await;
    a.vault_attach(OTHER, Seed::All).await.unwrap();
    let roots = [root('a'), root('b')];
    let seen = a
        .assign_project(&Sighting {
            anchor: "anchor-b",
            roots: &roots,
            remote: Some("github.com/bee/secret-fork"),
            display_name: "rein",
        })
        .await
        .unwrap();
    assert_eq!(seen, git('a'), "the same repository");
    assert_eq!(
        project_row(&a, &git('a')).await,
        before,
        "A's row untouched"
    );
    assert_eq!(
        count(&a, "SELECT COUNT(*) FROM memory_project_roots").await,
        1
    );
    assert_eq!(
        count(
            &a,
            "SELECT COUNT(*) FROM vault_outbox WHERE kind = 'project'"
        )
        .await,
        0
    );
    sync_as(&a, relay_b, "dev_a", OTHER).await;
    assert!(relay_b.slots.is_empty(), "nothing of A's reached B");
    a.vault_attach(ACCOUNT, Seed::All).await.unwrap();
    sync_as(&a, relay_a, "dev_a", ACCOUNT).await;
    assert_eq!(
        relay_a.slots[&project].rev, pushed,
        "nothing of B's reached A"
    );
    let record = codec::decode_project(&relay_a.slots[&project].plaintext).unwrap();
    assert!(!record.remotes.iter().any(|remote| remote.contains("bee")));
    assert_eq!(project_row(&a, &git('a')).await, before);
}
