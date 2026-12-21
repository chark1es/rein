//! Store, search and assembly tests against a real SQLite file.

use std::collections::HashSet;

use chrono::Utc;
use rein_protocol::{
    HarnessKind, MemoryDelivery, MemoryFilter, MemoryKind, MemoryOrigin, MemoryScopeKind,
    MemoryStatus, MemoryTier, ThreadId,
};

use crate::retrieve::{assemble, search};
use crate::store::{Change, DeleteScope, InjectionRecord, NewMemory};
use crate::{Access, Actor, MemoryError, MemoryStore, ScopeSet};

fn new(kind: MemoryScopeKind, id: &str, title: &str, body: &str) -> NewMemory {
    let note_kind = match kind {
        MemoryScopeKind::Global => Some(MemoryKind::Preference),
        MemoryScopeKind::Project => Some(MemoryKind::Fact),
        MemoryScopeKind::Thread => None,
        MemoryScopeKind::Machine => Some(MemoryKind::Lesson),
    };
    NewMemory {
        kind: note_kind,
        scope_kind: kind,
        scope_id: id.into(),
        title: title.into(),
        body: body.into(),
        details: None,
        tags: Vec::new(),
        origin: MemoryOrigin::AgentProposed,
        status: MemoryStatus::Active,
        pinned: false,
        accepted: false,
        local_only: false,
        external_ctx: false,
        origin_model: None,
        proposal: None,
        source_harness: Some(HarnessKind::ClaudeCode),
        source_thread_id: Some(ThreadId::new("th_a")),
        source_turn_id: None,
        expires_at: None,
    }
}

fn project(key: &str) -> Access {
    Access::Scoped(ScopeSet {
        global: true,
        project: Some(key.into()),
        aliases: Vec::new(),
        threads: vec!["th_a".into()],
    })
}

async fn file_store() -> (tempfile::TempDir, MemoryStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = MemoryStore::open(dir.path().join("memory.db"))
        .await
        .unwrap();
    (dir, store)
}

#[tokio::test]
async fn migrations_run_on_an_empty_file_and_reopen_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let store = MemoryStore::open(&path).await.unwrap();
    let saved = store
        .insert(
            new(MemoryScopeKind::Global, "global", "Prefers pnpm", ""),
            &Actor::User,
            "test",
        )
        .await
        .unwrap();
    store.close().await;
    let reopened = MemoryStore::open(&path).await.unwrap();
    let read = reopened.get(&saved.id, &Access::Everything).await.unwrap();
    assert_eq!(read.map(|memory| memory.title), Some("Prefers pnpm".into()));
    assert!(reopened.storage_bytes().await > 0);
}

#[tokio::test]
async fn crud_writes_a_revision_for_every_change() {
    let (_dir, store) = file_store().await;
    let memory = store
        .insert(
            new(
                MemoryScopeKind::Project,
                "git:a",
                "Build with make",
                "make all",
            ),
            &Actor::User,
            "created",
        )
        .await
        .unwrap();
    assert_eq!(memory.revision, 1);
    let updated = store
        .update(
            &memory.id,
            Change {
                body: Some("make release".into()),
                ..Change::default()
            },
            &Actor::User,
            "edited",
            Some(1),
        )
        .await
        .unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.body, "make release");
    let stale = store
        .update(
            &memory.id,
            Change::default(),
            &Actor::User,
            "stale",
            Some(1),
        )
        .await;
    assert!(matches!(stale, Err(MemoryError::Conflict(_))));
    let revisions = store.revisions(&memory.id).await.unwrap();
    assert_eq!(revisions.len(), 2);
    assert_eq!(revisions[0].revision, 2);
    assert_eq!(revisions[0].reason, "edited");
    assert_eq!(revisions[1].snapshot.body, "make all");
}

#[tokio::test]
async fn search_finds_by_keyword_and_follows_edits() {
    let (_dir, store) = file_store().await;
    let memory = store
        .insert(
            new(
                MemoryScopeKind::Project,
                "git:a",
                "Flaky auth test",
                "Retry the login fixture twice",
            ),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let hits = search(
        &store,
        &project("git:a"),
        "why is the auth test failing",
        &MemoryFilter::default(),
        10,
    )
    .await
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].matched.contains(&"auth".to_owned()));
    store
        .update(
            &memory.id,
            Change {
                title: Some("Slow database migrations".into()),
                body: Some("Run them in a transaction".into()),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();
    let stale = search(
        &store,
        &project("git:a"),
        "auth",
        &MemoryFilter::default(),
        10,
    )
    .await
    .unwrap();
    assert!(stale.is_empty(), "the FTS row followed the edit");
    let fresh = search(
        &store,
        &project("git:a"),
        "migrations",
        &MemoryFilter::default(),
        10,
    )
    .await
    .unwrap();
    assert_eq!(fresh.len(), 1);
}

#[tokio::test]
async fn hostile_queries_are_searched_as_text() {
    let (_dir, store) = file_store().await;
    store
        .insert(
            new(MemoryScopeKind::Global, "global", "Near the end", "body"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    for query in ["NEAR(", "title:x*", "\"", "a OR", ")(", "^near", "-", "*"] {
        let result = search(
            &store,
            &Access::Everything,
            query,
            &MemoryFilter::default(),
            10,
        )
        .await;
        assert!(result.is_ok(), "{query} broke the query: {result:?}");
    }
}

#[tokio::test]
async fn scope_filters_apply_before_ranking() {
    let (_dir, store) = file_store().await;
    // Many strong matches in another project must not crowd out the one weak
    // match in the caller's project.
    for i in 0..30 {
        store
            .insert(
                new(
                    MemoryScopeKind::Project,
                    "git:other",
                    &format!("deploy deploy deploy {i}"),
                    "deploy",
                ),
                &Actor::User,
                "",
            )
            .await
            .unwrap();
    }
    store
        .insert(
            new(
                MemoryScopeKind::Project,
                "git:mine",
                "How to deploy",
                "ask first",
            ),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let hits = search(
        &store,
        &project("git:mine"),
        "deploy",
        &MemoryFilter::default(),
        5,
    )
    .await
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].memory.scope.id, "git:mine");
    let (page, _) = store
        .list(&project("git:mine"), &MemoryFilter::default(), None, 100)
        .await
        .unwrap();
    assert!(page.iter().all(|memory| memory.scope.id != "git:other"));
}

#[tokio::test]
async fn another_threads_working_memory_is_not_found() {
    let (_dir, store) = file_store().await;
    let theirs = store
        .insert(
            new(MemoryScopeKind::Thread, "th_b", "B scratch", "secret plan"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    assert!(
        store
            .get(&theirs.id, &project("git:a"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .get(&theirs.id, &Access::Everything)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .get(&theirs.id, &Access::nothing())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn delete_tombstones_and_removes_every_trace() {
    let (_dir, store) = file_store().await;
    let memory = store
        .insert(
            new(
                MemoryScopeKind::Project,
                "git:a",
                "Use tabs",
                "in Makefiles",
            ),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let hash = crate::model::content_hash(&memory.title, &memory.body);
    store.delete(&memory.id, &Actor::User).await.unwrap();
    assert!(
        store
            .get(&memory.id, &Access::Everything)
            .await
            .unwrap()
            .is_none()
    );
    assert!(store.revisions(&memory.id).await.unwrap().is_empty());
    assert!(
        store
            .is_tombstoned(&hash, MemoryScopeKind::Project, "git:a")
            .await
            .unwrap()
    );
    assert!(
        !store
            .is_tombstoned(&hash, MemoryScopeKind::Project, "git:b")
            .await
            .unwrap()
    );
    let hits = search(
        &store,
        &Access::Everything,
        "tabs makefiles",
        &MemoryFilter::default(),
        10,
    )
    .await
    .unwrap();
    assert!(hits.is_empty(), "the FTS row went with the delete");
}

#[tokio::test]
async fn bulk_delete_by_scope_only_touches_that_scope() {
    let (_dir, store) = file_store().await;
    store
        .insert(
            new(MemoryScopeKind::Project, "git:a", "one", ""),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    store
        .insert(
            new(MemoryScopeKind::Project, "git:a", "two", ""),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    store
        .insert(
            new(MemoryScopeKind::Global, "global", "three", ""),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let removed = store
        .delete_where(
            &DeleteScope::Scope(MemoryScopeKind::Project, "git:a".into()),
            &Actor::User,
        )
        .await
        .unwrap();
    assert_eq!(removed.len(), 2);
    assert_eq!(store.status_counts().await.unwrap().active, 1);
    let all = store
        .delete_where(&DeleteScope::All, &Actor::User)
        .await
        .unwrap();
    assert_eq!(all.len(), 1);
}

#[tokio::test]
async fn lists_page_with_pinned_first() {
    let (_dir, store) = file_store().await;
    for i in 0..7 {
        let mut memory = new(MemoryScopeKind::Global, "global", &format!("note {i}"), "");
        memory.pinned = i == 2;
        store.insert(memory, &Actor::User, "").await.unwrap();
    }
    let (first, cursor) = store
        .list(&Access::Everything, &MemoryFilter::default(), None, 3)
        .await
        .unwrap();
    assert_eq!(first.len(), 3);
    assert!(first[0].pinned);
    let (second, cursor) = store
        .list(
            &Access::Everything,
            &MemoryFilter::default(),
            cursor.as_deref(),
            3,
        )
        .await
        .unwrap();
    let (third, end) = store
        .list(
            &Access::Everything,
            &MemoryFilter::default(),
            cursor.as_deref(),
            3,
        )
        .await
        .unwrap();
    assert_eq!(second.len(), 3);
    assert_eq!(third.len(), 1);
    assert!(end.is_none());
    let ids: HashSet<_> = first
        .iter()
        .chain(&second)
        .chain(&third)
        .map(|m| m.id.clone())
        .collect();
    assert_eq!(ids.len(), 7, "pages neither repeat nor skip");
}

#[tokio::test]
async fn concurrent_writes_all_land() {
    let (_dir, store) = file_store().await;
    let mut tasks = Vec::new();
    for i in 0..24 {
        let store = store.clone();
        tasks.push(tokio::spawn(async move {
            store
                .insert(
                    new(
                        MemoryScopeKind::Global,
                        "global",
                        &format!("parallel {i}"),
                        "x",
                    ),
                    &Actor::User,
                    "",
                )
                .await
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(store.status_counts().await.unwrap().active, 24);
}

#[tokio::test]
async fn concurrent_edits_of_one_memory_keep_every_revision() {
    let (_dir, store) = file_store().await;
    let memory = store
        .insert(
            new(MemoryScopeKind::Global, "global", "counter", ""),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for i in 0..10 {
        let store = store.clone();
        let id = memory.id.clone();
        tasks.push(tokio::spawn(async move {
            store
                .update(
                    &id,
                    Change {
                        body: Some(format!("edit {i}")),
                        ..Change::default()
                    },
                    &Actor::User,
                    "",
                    None,
                )
                .await
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    let read = store
        .get(&memory.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.revision, 11);
    assert_eq!(store.revisions(&memory.id).await.unwrap().len(), 11);
}

#[tokio::test]
async fn assembly_skips_what_the_session_already_has_at_that_revision() {
    let (_dir, store) = file_store().await;
    let mut pinned = new(MemoryScopeKind::Project, "git:a", "Always run clippy", "");
    pinned.pinned = true;
    let pinned = store.insert(pinned, &Actor::User, "").await.unwrap();
    store
        .insert(
            new(
                MemoryScopeKind::Project,
                "git:a",
                "Auth tests are flaky",
                "retry twice",
            ),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let access = project("git:a");
    let core = store.core_candidates(&access, 50).await.unwrap();
    let relevant = search(
        &store,
        &access,
        "fix the auth tests",
        &MemoryFilter::default(),
        10,
    )
    .await
    .unwrap();
    let first = assemble(core.clone(), relevant.clone(), &HashSet::new(), 800, 1500);
    assert_eq!(first.chosen.len(), 2);
    assert_eq!(first.chosen[0].tier, MemoryTier::Core);
    assert_eq!(first.chosen[1].tier, MemoryTier::Relevant);
    assert!(
        first
            .block
            .as_deref()
            .unwrap()
            .contains("Always run clippy (project · ")
    );

    let sent: HashSet<_> = first
        .chosen
        .iter()
        .map(|item| (item.memory.id.clone(), item.memory.revision))
        .collect();
    let again = assemble(core, relevant, &sent, 800, 1500);
    assert!(again.chosen.is_empty());
    assert!(again.block.is_none());

    // An edited memory is sent again.
    let edited = store
        .update(
            &pinned.id,
            Change {
                body: Some("with -D warnings".into()),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();
    let core = store.core_candidates(&access, 50).await.unwrap();
    let third = assemble(core, Vec::new(), &sent, 800, 1500);
    assert_eq!(third.chosen.len(), 1);
    assert_eq!(third.chosen[0].memory.revision, edited.revision);
}

#[tokio::test]
async fn assembly_keeps_each_tier_inside_its_budget() {
    let (_dir, store) = file_store().await;
    for i in 0..20 {
        let mut memory = new(
            MemoryScopeKind::Global,
            "global",
            &format!("pinned {i}"),
            &"word ".repeat(40),
        );
        memory.pinned = true;
        store.insert(memory, &Actor::User, "").await.unwrap();
    }
    let core = store
        .core_candidates(&Access::Everything, 50)
        .await
        .unwrap();
    let assembly = assemble(core, Vec::new(), &HashSet::new(), 200, 1500);
    let used: u32 = assembly.chosen.iter().map(|item| item.tokens).sum();
    assert!(used <= 200, "{used}");
    assert!(!assembly.chosen.is_empty());
}

#[tokio::test]
async fn injections_are_recorded_and_counted_without_raising_rank() {
    let (_dir, store) = file_store().await;
    let memory = store
        .insert(
            new(
                MemoryScopeKind::Global,
                "global",
                "Prefers short replies",
                "",
            ),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let record = InjectionRecord {
        thread_id: ThreadId::new("th_a"),
        session_key: "th_a:boot:1:0".into(),
        memory_id: memory.id.clone(),
        revision: 1,
        tier: MemoryTier::Core,
        delivery: MemoryDelivery::Prompt,
        tokens: 12,
        reasons: vec!["written by you".into(), "keyword: shortreplies".into()],
        turn_id: None,
        at: Utc::now(),
    };
    store.record_injections(&[record]).await.unwrap();
    let sent = store.session_injections("th_a:boot:1:0").await.unwrap();
    assert_eq!(sent, vec![(memory.id.clone(), 1)]);
    let rows = store
        .thread_injections(&ThreadId::new("th_a"), 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.as_deref(), Some("Prefers short replies"));
    let read = store
        .get(&memory.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.injected_count, 1);
    // The injection row survives a delete, without the text.
    store.delete(&memory.id, &Actor::User).await.unwrap();
    let rows = store
        .thread_injections(&ThreadId::new("th_a"), 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, None);
    assert!(
        rows[0].0.reasons.is_empty(),
        "a deleted memory's injection keeps its id, not the reasons that quoted it"
    );
}

#[tokio::test]
async fn thread_settings_persist() {
    let (_dir, store) = file_store().await;
    let thread = ThreadId::new("th_x");
    assert!(!store.thread_disabled(&thread).await.unwrap());
    store.set_thread_disabled(&thread, true).await.unwrap();
    assert!(store.thread_disabled(&thread).await.unwrap());
    store.set_thread_disabled(&thread, false).await.unwrap();
    assert!(!store.thread_disabled(&thread).await.unwrap());
}

// ----- agent writes, authorized inside the write transaction ---------------

use std::sync::Arc;

use chrono::{DateTime, TimeDelta};
use rein_protocol::{Memory, MemoryId, MemoryProposal};

use crate::handles::Resolved;
use crate::store::{AgentChange, AgentWrite, ForgetAs, Refusal, Review, WriteAuthority};

/// A credential-shaped string, built at runtime.
fn fake_token() -> String {
    format!("{}{}", "ghp_", "Ab3dE6gH9jK2mN5pQ8sT1vW4yZ7".repeat(2))
}

fn agent(thread: &str) -> Actor {
    Actor::Agent {
        harness: HarnessKind::Codex,
        thread_id: ThreadId::new(thread),
    }
}

/// A token bound to `thread` in project `git:a`. It reads global and project
/// notes and its own legacy thread notes, and writes project and (as
/// suggestions) global notes. Its lineage is itself.
fn authority(thread: &str) -> WriteAuthority {
    WriteAuthority {
        actor: agent(thread),
        read: Access::Scoped(ScopeSet {
            global: true,
            project: Some("git:a".into()),
            aliases: Vec::new(),
            threads: vec![thread.to_owned()],
        }),
        write: ScopeSet {
            global: true,
            project: Some("git:a".into()),
            aliases: Vec::new(),
            threads: Vec::new(),
        },
        thread_id: Some(ThreadId::new(thread)),
        lineage: vec![thread.to_owned()],
        external: false,
        suggest_only: false,
    }
}

/// A memory the person wrote.
fn persons(kind: MemoryScopeKind, id: &str, title: &str, body: &str) -> NewMemory {
    let mut memory = new(kind, id, title, body);
    memory.origin = MemoryOrigin::UserAuthored;
    memory.accepted = true;
    memory.source_harness = None;
    memory.source_thread_id = None;
    memory
}

fn agent_note(kind: MemoryScopeKind, id: &str, thread: &str, title: &str) -> NewMemory {
    let mut memory = new(kind, id, title, "body");
    memory.source_harness = Some(HarnessKind::Codex);
    memory.source_thread_id = Some(ThreadId::new(thread));
    memory
}

fn as_suggestion(mut memory: NewMemory) -> NewMemory {
    memory.status = MemoryStatus::Suggested;
    memory.proposal = Some(MemoryProposal::Create);
    memory
}

fn body(text: &str) -> AgentChange {
    AgentChange {
        body: Some(text.into()),
        ..AgentChange::default()
    }
}

/// Saves an agent note in `git:a` as `thread` and returns it.
async fn saved(store: &MemoryStore, thread: &str, title: &str) -> Memory {
    match store
        .agent_insert(
            agent_note(MemoryScopeKind::Project, "git:a", thread, title),
            &authority(thread),
            "",
            None,
        )
        .await
        .unwrap()
    {
        AgentWrite::Created { memory, .. } => memory,
        other => panic!("{other:?}"),
    }
}

async fn read(store: &MemoryStore, id: &MemoryId) -> Memory {
    store.get(id, &Access::Everything).await.unwrap().unwrap()
}

fn days_ago(days: i64) -> DateTime<Utc> {
    Utc::now() - TimeDelta::days(days)
}

/// Moves a note's synced `updated_at` back, as if its last change was
/// `days` ago.
async fn last_changed(store: &MemoryStore, id: &MemoryId, days: i64) {
    sqlx::query("UPDATE memories SET updated_at = ? WHERE id = ?")
        .bind(crate::store::ts(days_ago(days)))
        .bind(id.as_str())
        .execute(store.pool())
        .await
        .unwrap();
}

/// Applies a change another computer made, the way pull apply will: a new
/// revision with a remote-device actor and no thread, written now, and the
/// record's own `updated_at` kept as sent.
async fn pulled(store: &MemoryStore, id: &MemoryId, sent_updated_days_ago: i64) -> Memory {
    let current = read(store, id).await;
    let mut snapshot = current.clone();
    snapshot.revision += 1;
    sqlx::query(
        "INSERT INTO memory_revisions (memory_id, revision, snapshot_json, actor, \
         actor_thread_id, reason, at) VALUES (?, ?, ?, 'laptop', NULL, 'pulled', ?)",
    )
    .bind(id.as_str())
    .bind(i64::from(snapshot.revision))
    .bind(serde_json::to_string(&snapshot).unwrap())
    .bind(crate::store::ts(Utc::now()))
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE memories SET revision = ?, updated_at = ? WHERE id = ?")
        .bind(i64::from(snapshot.revision))
        .bind(crate::store::ts(days_ago(sent_updated_days_ago)))
        .bind(id.as_str())
        .execute(store.pool())
        .await
        .unwrap();
    read(store, id).await
}

async fn count_in_git_a(store: &MemoryStore) -> usize {
    store
        .list(
            &Access::Everything,
            &MemoryFilter {
                project_key: Some("git:a".into()),
                statuses: vec![
                    MemoryStatus::Active,
                    MemoryStatus::Suggested,
                    MemoryStatus::Archived,
                    MemoryStatus::Superseded,
                ],
                ..MemoryFilter::default()
            },
            None,
            100,
        )
        .await
        .unwrap()
        .0
        .len()
}

#[tokio::test]
async fn legacy_thread_notes_are_read_only_and_new_writes_name_project_or_global() {
    let (_dir, store) = file_store().await;
    let legacy = store
        .insert(
            new(MemoryScopeKind::Thread, "th_a", "Parser plan", "scratch"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let author = authority("th_a");
    // Still readable until it expires.
    assert!(store.get(&legacy.id, &author.read).await.unwrap().is_some());
    let update = store
        .agent_update(&legacy.id, body("rewritten"), legacy.revision, &author, "x")
        .await;
    assert!(
        matches!(update, Err(MemoryError::Forbidden(_))),
        "{update:?}"
    );
    let forget = store
        .agent_forget(
            &legacy.id,
            legacy.revision,
            &author,
            "x",
            ForgetAs::Outdated,
        )
        .await;
    assert!(
        matches!(forget, Err(MemoryError::Forbidden(_))),
        "{forget:?}"
    );
    for (kind, id) in [
        (MemoryScopeKind::Thread, "th_a"),
        (MemoryScopeKind::Machine, "host_a"),
    ] {
        let insert = store
            .agent_insert(agent_note(kind, id, "th_a", "Sneaky"), &author, "", None)
            .await;
        assert!(
            matches!(insert, Err(MemoryError::Forbidden(_))),
            "{insert:?}"
        );
    }
    // Another project is not reachable at all.
    let other = store
        .insert(
            new(MemoryScopeKind::Project, "git:b", "Elsewhere", ""),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let missing = store
        .agent_update(&other.id, body("x"), 1, &author, "x")
        .await;
    assert!(
        matches!(missing, Err(MemoryError::NotFound(_))),
        "{missing:?}"
    );
}

#[tokio::test]
async fn project_notes_are_active_and_global_external_or_outside_ones_are_suggestions() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let note = saved(&store, "th_a", "Run make check").await;
    assert_eq!(note.status, MemoryStatus::Active);
    assert_eq!(note.kind, Some(MemoryKind::Fact));
    // Global: only as a suggestion.
    let active = store
        .agent_insert(
            agent_note(MemoryScopeKind::Global, "global", "th_a", "Likes tabs"),
            &author,
            "",
            None,
        )
        .await;
    assert!(
        matches!(active, Err(MemoryError::Forbidden(_))),
        "{active:?}"
    );
    let global = store
        .agent_insert(
            as_suggestion(agent_note(
                MemoryScopeKind::Global,
                "global",
                "th_a",
                "Likes tabs",
            )),
            &author,
            "",
            None,
        )
        .await
        .unwrap();
    assert!(
        matches!(&global, AgentWrite::Created { memory, .. } if memory.status == MemoryStatus::Suggested),
        "{global:?}"
    );
    // A turn that read the web: only as a suggestion, flagged.
    let mut external = authority("th_a");
    external.external = true;
    let refused = store
        .agent_insert(
            agent_note(MemoryScopeKind::Project, "git:a", "th_a", "Read on a blog"),
            &external,
            "",
            None,
        )
        .await;
    assert!(
        matches!(refused, Err(MemoryError::Forbidden(_))),
        "{refused:?}"
    );
    match store
        .agent_insert(
            as_suggestion(agent_note(
                MemoryScopeKind::Project,
                "git:a",
                "th_a",
                "Read on a blog",
            )),
            &external,
            "",
            None,
        )
        .await
        .unwrap()
    {
        AgentWrite::Created { memory, .. } => {
            assert_eq!(memory.status, MemoryStatus::Suggested);
            assert!(memory.external_ctx);
        }
        other => panic!("{other:?}"),
    }
    // An outside agent: always a suggestion.
    let mut outside = authority("th_a");
    outside.suggest_only = true;
    outside.actor = Actor::Outside {
        client: "notes-app".into(),
    };
    outside.thread_id = None;
    let mut proposed = as_suggestion(new(MemoryScopeKind::Project, "git:a", "From outside", ""));
    proposed.source_harness = None;
    proposed.source_thread_id = None;
    match store
        .agent_insert(proposed, &outside, "", None)
        .await
        .unwrap()
    {
        AgentWrite::Created { memory, .. } => {
            assert_eq!(memory.status, MemoryStatus::Suggested);
            assert_eq!(memory.author, rein_protocol::MemoryAuthor::Outside);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_pin_between_an_agents_read_and_its_write_is_never_overwritten() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let note = saved(&store, "th_a", "Run make test").await;
    // The agent read revision 1; the person pins it while the update waits.
    let pause = store.pause_next_agent_write();
    let pending = tokio::spawn({
        let store = store.clone();
        let author = author.clone();
        let id = note.id.clone();
        async move {
            store
                .agent_update(&id, body("run make check"), 1, &author, "x")
                .await
        }
    });
    pause.reached.notified().await;
    store
        .update(
            &note.id,
            Change {
                pinned: Some(true),
                ..Change::default()
            },
            &Actor::User,
            "pinned",
            None,
        )
        .await
        .unwrap();
    pause.resume.notify_one();
    let outcome = pending.await.unwrap().unwrap();
    assert!(
        matches!(
            outcome,
            AgentWrite::Stale {
                current_revision: 2
            }
        ),
        "{outcome:?}"
    );
    let pinned = read(&store, &note.id).await;
    assert!(pinned.pinned);
    assert_eq!(pinned.body, "body");
    // Re-read at the new revision: the pinned note gets a proposal.
    let outcome = store
        .agent_update(
            &note.id,
            body("run make check"),
            pinned.revision,
            &author,
            "x",
        )
        .await
        .unwrap();
    assert!(
        matches!(&outcome, AgentWrite::Proposed(suggestion) if suggestion.status == MemoryStatus::Suggested),
        "{outcome:?}"
    );
    assert_eq!(read(&store, &note.id).await.body, "body");
}

#[tokio::test]
async fn a_delete_during_a_pending_remember_is_not_undone() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let existing = store
        .insert(
            new(
                MemoryScopeKind::Project,
                "git:a",
                "Use the staging db",
                "body",
            ),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let pause = store.pause_next_agent_write();
    let pending = tokio::spawn({
        let store = store.clone();
        let author = author.clone();
        async move {
            store
                .agent_insert(
                    agent_note(
                        MemoryScopeKind::Project,
                        "git:a",
                        "th_a",
                        "Use the staging db",
                    ),
                    &author,
                    "",
                    None,
                )
                .await
        }
    });
    pause.reached.notified().await;
    store.delete(&existing.id, &Actor::User).await.unwrap();
    pause.resume.notify_one();
    let outcome = pending.await.unwrap().unwrap();
    assert!(
        matches!(outcome, AgentWrite::Refused(Refusal::Tombstoned)),
        "{outcome:?}"
    );
    assert_eq!(store.status_counts().await.unwrap().active, 0);
}

#[tokio::test]
async fn identical_concurrent_remembers_save_one_memory() {
    let (_dir, store) = file_store().await;
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let store = store.clone();
        tasks.push(tokio::spawn(async move {
            store
                .agent_insert(
                    agent_note(MemoryScopeKind::Project, "git:a", "th_a", "One fact"),
                    &authority("th_a"),
                    "",
                    None,
                )
                .await
                .unwrap()
        }));
    }
    let mut created = 0;
    for task in tasks {
        match task.await.unwrap() {
            AgentWrite::Created { .. } => created += 1,
            AgentWrite::Duplicate(_) => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(created, 1);
    assert_eq!(store.status_counts().await.unwrap().active, 1);
}

#[tokio::test]
async fn an_exact_duplicate_writes_nothing_and_marks_the_note_used_today() {
    let (_dir, store) = file_store().await;
    let note = saved(&store, "th_a", "Run the suite with make check").await;
    assert!(note.last_used_at.is_none());
    let again = store
        .agent_insert(
            agent_note(
                MemoryScopeKind::Project,
                "git:a",
                "th_b",
                "run the suite with  MAKE check",
            ),
            &authority("th_b"),
            "",
            None,
        )
        .await
        .unwrap();
    assert!(
        matches!(&again, AgentWrite::Duplicate(memory) if memory.id == note.id),
        "{again:?}"
    );
    let after = read(&store, &note.id).await;
    assert_eq!(after.revision, note.revision, "not an edit");
    assert_eq!(
        after.updated_at, note.updated_at,
        "not a change for the 7-day rule"
    );
    let used = after.last_used_at.expect("used today");
    assert_eq!(used, crate::store::today());
    assert_eq!(count_in_git_a(&store).await, 1);
}

#[tokio::test]
async fn near_duplicates_are_refused_or_listed_as_advice() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let mut first = agent_note(
        MemoryScopeKind::Project,
        "git:a",
        "th_a",
        "Run the integration suite with make check",
    );
    first.body = "make check runs the database migrations first and then the tests".into();
    let first = match store.agent_insert(first, &author, "", None).await.unwrap() {
        AgentWrite::Created { memory, .. } => memory,
        other => panic!("{other:?}"),
    };
    let mut restated = agent_note(
        MemoryScopeKind::Project,
        "git:a",
        "th_a",
        "Run the integration suite with make check",
    );
    restated.body = "make check runs the database migrations first and then the tests too".into();
    match store
        .agent_insert(restated, &author, "", None)
        .await
        .unwrap()
    {
        AgentWrite::Similar(candidates) => assert_eq!(candidates[0].id, first.id),
        other => panic!("{other:?}"),
    }
    assert_eq!(count_in_git_a(&store).await, 1, "nothing written");
    let mut related = agent_note(
        MemoryScopeKind::Project,
        "git:a",
        "th_a",
        "Run the integration suite with make check",
    );
    related.body = "it needs docker running".into();
    match store
        .agent_insert(related, &author, "", None)
        .await
        .unwrap()
    {
        AgentWrite::Created {
            memory, similar, ..
        } => {
            assert_eq!(memory.status, MemoryStatus::Active);
            assert_eq!(similar.len(), 1);
            assert_eq!(similar[0].id, first.id);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_agent_update_follows_the_seven_day_lineage_rule() {
    let (_dir, store) = file_store().await;
    // Another lineage, last changed 8 days ago: fixed in place.
    let old = saved(&store, "th_other", "Build with make").await;
    last_changed(&store, &old.id, 8).await;
    let outcome = store
        .agent_update(
            &old.id,
            body("make all"),
            old.revision,
            &authority("th_a"),
            "fix",
        )
        .await
        .unwrap();
    assert!(
        matches!(&outcome, AgentWrite::Updated(memory) if memory.body == "make all"),
        "{outcome:?}"
    );

    // Another lineage, changed 1 day ago: a sibling, linked both ways.
    let recent = saved(&store, "th_other", "Deploy from main").await;
    last_changed(&store, &recent.id, 1).await;
    let outcome = store
        .agent_update(
            &recent.id,
            body("deploy from release"),
            recent.revision,
            &authority("th_a"),
            "fix",
        )
        .await
        .unwrap();
    let (sibling, target) = match outcome {
        AgentWrite::Sibling { memory, target } => (memory, target),
        other => panic!("{other:?}"),
    };
    assert_eq!(sibling.conflicts_with.as_ref(), Some(&recent.id));
    assert_eq!(target.conflicts_with.as_ref(), Some(&sibling.id));
    assert_eq!(
        target.status,
        MemoryStatus::Active,
        "the target stays in use"
    );
    assert_eq!(target.body, "body", "and unchanged");
    assert_eq!(sibling.body, "deploy from release");
    assert_eq!(sibling.status, MemoryStatus::Active);

    // A write to either side of the open pair never makes a third row.
    let before = count_in_git_a(&store).await;
    let target = read(&store, &recent.id).await;
    let outcome = store
        .agent_update(
            &target.id,
            body("deploy from tags"),
            target.revision,
            &authority("th_a"),
            "again",
        )
        .await
        .unwrap();
    assert!(
        matches!(&outcome, AgentWrite::Updated(memory) if memory.id == sibling.id && memory.body == "deploy from tags"),
        "the newer side, written by this lineage, is updated: {outcome:?}"
    );
    let sibling = read(&store, &sibling.id).await;
    let outcome = store
        .agent_update(
            &sibling.id,
            body("deploy from a branch"),
            sibling.revision,
            &authority("th_third"),
            "mine",
        )
        .await
        .unwrap();
    assert!(
        matches!(outcome, AgentWrite::Proposed(_)),
        "another lineage only proposes: {outcome:?}"
    );
    let proposals = 1;
    assert_eq!(
        count_in_git_a(&store).await,
        before + proposals,
        "no third side"
    );

    // Its own lineage's note changed 1 day ago: in place.
    let own = saved(&store, "th_a", "Lint with clippy").await;
    last_changed(&store, &own.id, 1).await;
    let outcome = store
        .agent_update(
            &own.id,
            body("clippy -D warnings"),
            own.revision,
            &authority("th_a"),
            "fix",
        )
        .await
        .unwrap();
    assert!(matches!(outcome, AgentWrite::Updated(_)), "{outcome:?}");

    // A fork of the writer is the same lineage.
    let forked = saved(&store, "th_parent", "Format with rustfmt").await;
    let mut fork = authority("th_fork");
    fork.lineage.push("th_parent".into());
    let outcome = store
        .agent_update(
            &forked.id,
            body("cargo fmt --all"),
            forked.revision,
            &fork,
            "fix",
        )
        .await
        .unwrap();
    assert!(matches!(outcome, AgentWrite::Updated(_)), "{outcome:?}");

    // Stale revision.
    let current = read(&store, &own.id).await;
    let outcome = store
        .agent_update(
            &own.id,
            body("x"),
            current.revision - 1,
            &authority("th_a"),
            "x",
        )
        .await
        .unwrap();
    assert!(
        matches!(outcome, AgentWrite::Stale { current_revision } if current_revision == current.revision),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn person_pinned_and_accepted_notes_only_get_proposals() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let mut pinned = agent_note(MemoryScopeKind::Project, "git:a", "th_a", "Pinned");
    pinned.pinned = true;
    let pinned = store.insert(pinned, &Actor::User, "").await.unwrap();
    let agents = saved(&store, "th_a", "Accepted").await;
    let (accepted, changed) = store.accept(&agents.id).await.unwrap();
    assert!(changed && accepted.accepted);
    for note in [mine, pinned, accepted] {
        let update = store
            .agent_update(&note.id, body("changed"), note.revision, &author, "x")
            .await
            .unwrap();
        assert!(matches!(update, AgentWrite::Proposed(_)), "{update:?}");
        let forget = store
            .agent_forget(&note.id, note.revision, &author, "x", ForgetAs::Incorrect)
            .await
            .unwrap();
        assert!(matches!(forget, AgentWrite::Proposed(_)), "{forget:?}");
        assert_eq!(read(&store, &note.id).await.status, MemoryStatus::Active);
    }
}

#[tokio::test]
async fn an_agent_forget_follows_the_seven_day_lineage_rule() {
    let (_dir, store) = file_store().await;
    let recent = saved(&store, "th_other", "Use port 8080").await;
    last_changed(&store, &recent.id, 1).await;
    let outcome = store
        .agent_forget(
            &recent.id,
            recent.revision,
            &authority("th_a"),
            "moved",
            ForgetAs::Outdated,
        )
        .await
        .unwrap();
    match outcome {
        AgentWrite::Proposed(suggestion) => assert!(matches!(
            suggestion.proposal,
            Some(MemoryProposal::Forget { ref target, .. }) if *target == recent.id
        )),
        other => panic!("{other:?}"),
    }
    let old = saved(&store, "th_other", "Use port 9090").await;
    last_changed(&store, &old.id, 8).await;
    let outcome = store
        .agent_forget(
            &old.id,
            old.revision,
            &authority("th_a"),
            "moved",
            ForgetAs::Outdated,
        )
        .await
        .unwrap();
    match outcome {
        AgentWrite::Archived(memory) => {
            assert_eq!(memory.status, MemoryStatus::Archived);
            assert!(memory.valid_to.is_some());
        }
        other => panic!("{other:?}"),
    }
    let own = saved(&store, "th_a", "Use port 7070").await;
    let outcome = store
        .agent_forget(
            &own.id,
            own.revision,
            &authority("th_a"),
            "wrong",
            ForgetAs::Incorrect,
        )
        .await
        .unwrap();
    assert!(matches!(outcome, AgentWrite::Archived(_)), "{outcome:?}");
    let revisions = store.revisions(&own.id).await.unwrap();
    assert!(
        revisions[0].reason.starts_with("incorrect: "),
        "{:?}",
        revisions[0].reason
    );
}

#[tokio::test]
async fn supersedes_follows_the_same_rule() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let remember = |title: &str, target: &MemoryId| {
        let store = store.clone();
        let author = author.clone();
        let note = agent_note(MemoryScopeKind::Project, "git:a", "th_a", title);
        let target = target.clone();
        async move {
            store
                .agent_insert(note, &author, "replaced", Some(&target))
                .await
        }
    };
    // Changed a day ago by another lineage: a pair, the target stays.
    let recent = saved(&store, "th_other", "Node 20 is required").await;
    last_changed(&store, &recent.id, 1).await;
    let (new_side, target) = match remember("Node 22 is required", &recent.id).await.unwrap() {
        AgentWrite::Sibling { memory, target } => (memory, target),
        other => panic!("{other:?}"),
    };
    assert_eq!(target.status, MemoryStatus::Active);
    assert!(target.superseded_by.is_none());
    assert_eq!(new_side.conflicts_with.as_ref(), Some(&recent.id));
    assert_eq!(target.conflicts_with.as_ref(), Some(&new_side.id));
    // A target already in an open pair: proposed.
    let outcome = remember("Node 24 is required", &recent.id).await.unwrap();
    assert!(matches!(outcome, AgentWrite::Proposed(_)), "{outcome:?}");
    // Eight days ago: superseded.
    let old = saved(&store, "th_other", "Python 3.11 is required").await;
    last_changed(&store, &old.id, 8).await;
    match remember("Python 3.12 is required", &old.id).await.unwrap() {
        AgentWrite::Created {
            memory, superseded, ..
        } => {
            assert_eq!(superseded.as_ref(), Some(&old.id));
            let old = read(&store, &old.id).await;
            assert_eq!(old.status, MemoryStatus::Superseded);
            assert_eq!(old.superseded_by.as_ref(), Some(&memory.id));
            assert!(old.valid_to.is_some());
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn recency_comes_from_the_synced_update_time_and_a_pull_is_another_lineage() {
    let (_dir, store) = file_store().await;
    // Written by this very lineage, then changed on another computer whose
    // record says 30 days ago (pulled just now): fixed in place.
    let note = saved(&store, "th_a", "Release with cargo dist").await;
    let note = pulled(&store, &note.id, 30).await;
    let outcome = store
        .agent_update(
            &note.id,
            body("release with dist build"),
            note.revision,
            &authority("th_a"),
            "fix",
        )
        .await
        .unwrap();
    assert!(matches!(outcome, AgentWrite::Updated(_)), "{outcome:?}");
    // The same, changed there a day ago: another lineage within the window.
    let note = saved(&store, "th_a", "Tag releases as rein X.Y.Z").await;
    let note = pulled(&store, &note.id, 1).await;
    let outcome = store
        .agent_update(
            &note.id,
            body("tag as vX.Y.Z"),
            note.revision,
            &authority("th_a"),
            "fix",
        )
        .await
        .unwrap();
    assert!(matches!(outcome, AgentWrite::Sibling { .. }), "{outcome:?}");
}

#[tokio::test]
async fn keep_this_one_resolves_a_pair() {
    let (_dir, store) = file_store().await;
    let first = saved(&store, "th_other", "Cache in redis").await;
    last_changed(&store, &first.id, 1).await;
    let sibling = match store
        .agent_update(
            &first.id,
            body("cache in memory"),
            first.revision,
            &authority("th_a"),
            "x",
        )
        .await
        .unwrap()
    {
        AgentWrite::Sibling { memory, .. } => memory,
        other => panic!("{other:?}"),
    };
    let counts = store.status_counts().await.unwrap();
    assert_eq!(counts.needs_review, 2, "both sides need review");
    let (kept, other) = store
        .resolve_conflict(&sibling.id, &Actor::User)
        .await
        .unwrap();
    assert_eq!(other, first.id);
    assert!(kept.accepted);
    assert!(kept.conflicts_with.is_none());
    let first = read(&store, &first.id).await;
    assert_eq!(first.status, MemoryStatus::Superseded);
    assert_eq!(first.superseded_by.as_ref(), Some(&sibling.id));
    assert!(first.conflicts_with.is_none());
    assert_eq!(store.status_counts().await.unwrap().needs_review, 0);
}

#[tokio::test]
async fn core_holds_pinned_person_and_accepted_notes_only() {
    let (_dir, store) = file_store().await;
    store
        .insert(
            persons(
                MemoryScopeKind::Global,
                "global",
                "Prefers terse answers",
                "",
            ),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let agents = saved(&store, "th_a", "Agent note").await;
    let accepted = saved(&store, "th_a", "Accepted agent note").await;
    store.accept(&accepted.id).await.unwrap();
    let core = store
        .core_candidates(&Access::Everything, 50)
        .await
        .unwrap();
    let titles: Vec<&str> = core.iter().map(|memory| memory.title.as_str()).collect();
    assert!(titles.contains(&"Prefers terse answers"));
    assert!(titles.contains(&"Accepted agent note"));
    assert!(!titles.iter().any(|title| *title == agents.title));
    // Project before global.
    assert_eq!(titles[0], "Accepted agent note");
}

#[tokio::test]
async fn accepting_a_title_change_never_reverts_a_later_body_edit() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let retitle = AgentChange {
        title: Some("Deploys and releases".into()),
        ..AgentChange::default()
    };
    let suggestion = match store
        .agent_update(&mine.id, retitle.clone(), 1, &author, "clearer")
        .await
        .unwrap()
    {
        AgentWrite::Proposed(suggestion) => suggestion,
        other => panic!("{other:?}"),
    };
    match &suggestion.proposal {
        Some(MemoryProposal::Update {
            target_revision,
            title,
            body,
            ..
        }) => {
            assert_eq!(*target_revision, 1);
            assert_eq!(title.as_deref(), Some("Deploys and releases"));
            assert_eq!(body, &None, "only the changed field is proposed");
        }
        other => panic!("{other:?}"),
    }
    store
        .update(
            &mine.id,
            Change {
                body: Some("from the release branch".into()),
                ..Change::default()
            },
            &Actor::User,
            "edited",
            None,
        )
        .await
        .unwrap();
    let accepted = store
        .review_suggestion(&suggestion.id, Review::Accept(None), &Actor::User)
        .await;
    assert!(
        matches!(accepted, Err(MemoryError::Conflict(_))),
        "{accepted:?}"
    );
    let current = read(&store, &mine.id).await;
    assert_eq!(current.title, "Deploys");
    assert_eq!(current.body, "from the release branch");
    let suggestion = match store
        .agent_update(&mine.id, retitle, current.revision, &author, "clearer")
        .await
        .unwrap()
    {
        AgentWrite::Proposed(suggestion) => suggestion,
        other => panic!("{other:?}"),
    };
    let accepted = store
        .review_suggestion(&suggestion.id, Review::Accept(None), &Actor::User)
        .await
        .unwrap()
        .memory
        .unwrap();
    assert_eq!(accepted.title, "Deploys and releases");
    assert_eq!(accepted.body, "from the release branch");
    assert!(
        store
            .get(&suggestion.id, &Access::Everything)
            .await
            .unwrap()
            .is_none()
    );
}

/// Live secret values: anything containing `value` is refused.
struct HeldValue(String);

impl rein_core::secrets::LiveSecrets for HeldValue {
    fn contains_live_secret(&self, text: &str) -> bool {
        text.contains(&self.0)
    }
}

#[tokio::test]
async fn credentials_are_refused_in_every_stored_text() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let token = fake_token();
    let note = saved(&store, "th_a", "Run make test").await;
    let update = store
        .agent_update(
            &note.id,
            body("run make check"),
            note.revision,
            &author,
            &token,
        )
        .await;
    assert!(matches!(update, Err(MemoryError::Secret(_))), "{update:?}");
    let forget = store
        .agent_forget(&note.id, note.revision, &author, &token, ForgetAs::Outdated)
        .await;
    assert!(matches!(forget, Err(MemoryError::Secret(_))), "{forget:?}");
    let mut detailed = agent_note(MemoryScopeKind::Project, "git:a", "th_a", "Detailed");
    detailed.details = Some(serde_json::json!({"why": token.clone()}));
    let insert = store.agent_insert(detailed, &author, "", None).await;
    assert!(matches!(insert, Err(MemoryError::Secret(_))), "{insert:?}");
    let user = store
        .update(
            &note.id,
            Change {
                tags: Some(vec![token.clone()]),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await;
    assert!(matches!(user, Err(MemoryError::Secret(_))), "{user:?}");
    let message = MemoryError::Secret(crate::secrets::SecretKind::ApiKey).to_string();
    assert!(!message.contains(&token));
    let (memories, revisions) = store.export().await.unwrap();
    let exported = serde_json::to_string(&(memories, revisions.len())).unwrap();
    assert!(!exported.contains(&token));
}

#[tokio::test]
async fn a_live_secret_card_value_is_refused_without_naming_it() {
    let (_dir, store) = file_store().await;
    // Low entropy: no pattern would catch it.
    let value = format!("{}-{}", "purple", "otter-42");
    store.set_live_secrets(Arc::new(HeldValue(value.clone())));
    let mut note = agent_note(MemoryScopeKind::Project, "git:a", "th_a", "Staging login");
    note.body = format!("the staging password is {value}");
    let refused = store.agent_insert(note, &authority("th_a"), "", None).await;
    match refused {
        Err(MemoryError::Secret(kind)) => {
            assert_eq!(kind, crate::secrets::SecretKind::LiveValue);
            assert!(!MemoryError::Secret(kind).to_string().contains(&value));
        }
        other => panic!("{other:?}"),
    }
    let person = store
        .insert(
            persons(MemoryScopeKind::Global, "global", "Login", &value),
            &Actor::User,
            "",
        )
        .await;
    assert!(matches!(person, Err(MemoryError::Secret(_))), "{person:?}");
    assert_eq!(store.status_counts().await.unwrap().active, 0);
}

/// A write that finds SQLite's write lock held by another connection waits
/// for it (`busy_timeout`) instead of failing with "database is locked".
#[tokio::test]
async fn a_write_waits_for_a_write_lock_held_elsewhere() {
    use sqlx::{ConnectOptions, Connection};
    let (dir, store) = file_store().await;
    let saved = store
        .insert(
            new(MemoryScopeKind::Project, "git:a", "Run make test", ""),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let mut other = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.path().join("memory.db"))
        .connect()
        .await
        .unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut other)
        .await
        .unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        sqlx::query("ROLLBACK").execute(&mut other).await.unwrap();
        other.close().await.unwrap();
    });
    let updated = store
        .update(
            &saved.id,
            Change {
                body: Some("run make check".into()),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await;
    release.await.unwrap();
    let updated = updated.unwrap();
    assert_eq!(updated.body, "run make check");
    assert_eq!(updated.revision, 2);
}

#[tokio::test]
async fn deleting_a_memory_removes_the_suggestions_about_it() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let change = match store
        .agent_update(&mine.id, body("from dev"), 1, &author, "x")
        .await
        .unwrap()
    {
        AgentWrite::Proposed(memory) => memory,
        other => panic!("{other:?}"),
    };
    let forget = match store
        .agent_forget(&mine.id, 1, &author, "no longer true", ForgetAs::Outdated)
        .await
        .unwrap()
    {
        AgentWrite::Proposed(memory) => memory,
        other => panic!("{other:?}"),
    };
    store.delete(&mine.id, &Actor::User).await.unwrap();
    for id in [&change.id, &forget.id] {
        assert!(store.get(id, &Access::Everything).await.unwrap().is_none());
        assert!(store.revisions(id).await.unwrap().is_empty());
    }
}

/// An agent's suggestion to save a global memory.
async fn global_suggestion(store: &MemoryStore, title: &str) -> Memory {
    match store
        .agent_insert(
            as_suggestion(agent_note(MemoryScopeKind::Global, "global", "th_a", title)),
            &authority("th_a"),
            "",
            None,
        )
        .await
        .unwrap()
    {
        AgentWrite::Created { memory, .. } => memory,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_reject_that_loses_to_an_accept_deletes_nothing() {
    let (_dir, store) = file_store().await;
    let suggestion = global_suggestion(&store, "Likes tabs").await;
    let pause = store.pause_next_agent_write();
    let reject = {
        let store = store.clone();
        let id = suggestion.id.clone();
        tokio::spawn(async move {
            store
                .review_suggestion(&id, Review::Reject, &Actor::User)
                .await
        })
    };
    pause.reached.notified().await;
    let accepted = store
        .review_suggestion(&suggestion.id, Review::Accept(None), &Actor::User)
        .await
        .unwrap()
        .memory
        .unwrap();
    assert_eq!(accepted.status, MemoryStatus::Active);
    assert!(accepted.accepted, "accepting a suggestion accepts the note");
    pause.resume.notify_one();
    let rejected = reject.await.unwrap();
    assert!(
        matches!(rejected, Err(MemoryError::Conflict(_))),
        "{rejected:?}"
    );
    let current = read(&store, &suggestion.id).await;
    assert_eq!(current.status, MemoryStatus::Active);
    assert!(
        !store
            .is_tombstoned(
                &crate::model::content_hash(&current.title, &current.body),
                MemoryScopeKind::Global,
                "global"
            )
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn an_accept_that_loses_to_a_reject_creates_nothing() {
    let (_dir, store) = file_store().await;
    let suggestion = global_suggestion(&store, "Likes spaces").await;
    let pause = store.pause_next_agent_write();
    let accept = {
        let store = store.clone();
        let id = suggestion.id.clone();
        tokio::spawn(async move {
            store
                .review_suggestion(&id, Review::Accept(None), &Actor::User)
                .await
        })
    };
    pause.reached.notified().await;
    store
        .review_suggestion(&suggestion.id, Review::Reject, &Actor::User)
        .await
        .unwrap();
    pause.resume.notify_one();
    let accepted = accept.await.unwrap();
    assert!(
        matches!(accepted, Err(MemoryError::NotFound(_))),
        "{accepted:?}"
    );
    assert_eq!(store.status_counts().await.unwrap().active, 0);
}

#[tokio::test]
async fn a_forget_proposal_never_deletes_a_memory_rewritten_since() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let suggestion = match store
        .agent_forget(
            &mine.id,
            mine.revision,
            &author,
            "stale",
            ForgetAs::Outdated,
        )
        .await
        .unwrap()
    {
        AgentWrite::Proposed(memory) => memory,
        other => panic!("{other:?}"),
    };
    let pause = store.pause_next_agent_write();
    let accept = {
        let store = store.clone();
        let id = suggestion.id.clone();
        tokio::spawn(async move {
            store
                .review_suggestion(&id, Review::Accept(None), &Actor::User)
                .await
        })
    };
    pause.reached.notified().await;
    store
        .update(
            &mine.id,
            Change {
                body: Some("from the release branch".into()),
                ..Change::default()
            },
            &Actor::User,
            "edited",
            None,
        )
        .await
        .unwrap();
    pause.resume.notify_one();
    let accepted = accept.await.unwrap();
    assert!(
        matches!(accepted, Err(MemoryError::Conflict(_))),
        "{accepted:?}"
    );
    assert_eq!(read(&store, &mine.id).await.body, "from the release branch");
    assert!(
        store
            .get(&suggestion.id, &Access::Everything)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn an_unchanged_forget_proposal_deletes_its_target() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let suggestion = match store
        .agent_forget(
            &mine.id,
            mine.revision,
            &author,
            "stale",
            ForgetAs::Outdated,
        )
        .await
        .unwrap()
    {
        AgentWrite::Proposed(memory) => memory,
        other => panic!("{other:?}"),
    };
    let reviewed = store
        .review_suggestion(&suggestion.id, Review::Accept(None), &Actor::User)
        .await
        .unwrap();
    assert!(reviewed.memory.is_none());
    assert_eq!(reviewed.target, Some(mine.id.clone()));
    assert!(
        store
            .get(&mine.id, &Access::Everything)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn editing_fields_a_proposed_change_does_not_carry_is_refused() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a");
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let retitle = AgentChange {
        title: Some("Deploys!".into()),
        ..AgentChange::default()
    };
    let suggestion = match store
        .agent_update(&mine.id, retitle, 1, &author, "x")
        .await
        .unwrap()
    {
        AgentWrite::Proposed(memory) => memory,
        other => panic!("{other:?}"),
    };
    let refused = store
        .review_suggestion(
            &suggestion.id,
            Review::Accept(Some(Change {
                local_only: Some(true),
                ..Change::default()
            })),
            &Actor::User,
        )
        .await;
    assert!(
        matches!(refused, Err(MemoryError::Invalid(_))),
        "{refused:?}"
    );
    let current = read(&store, &mine.id).await;
    assert_eq!(current.title, "Deploys");
    assert_eq!(current.kind, Some(MemoryKind::Fact));
}

#[tokio::test]
async fn handles_are_the_same_on_two_stores_and_every_ref_form_resolves() {
    let (dir, store) = file_store().await;
    let a = saved(&store, "th_a", "First note").await;
    let b = saved(&store, "th_a", "Second note").await;
    store.close().await;
    // The pool's close returns before SQLite's own close has checkpointed
    // the log into the file: wait for it, so the file alone holds the notes.
    let wal = dir.path().join("memory.db-wal");
    for _ in 0..200 {
        if !wal.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // A second computer holding the same ids.
    let copy = dir.path().join("copy.db");
    // A log still there after the wait holds the last writes: the copy
    // takes it too. One that goes between the check and the copy was
    // checkpointed into the file already.
    for suffix in ["", "-wal", "-shm"] {
        let from = dir.path().join(format!("memory.db{suffix}"));
        match std::fs::copy(&from, dir.path().join(format!("copy.db{suffix}"))) {
            Ok(_) => {}
            Err(error) if !suffix.is_empty() && error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("copy memory.db{suffix}: {error}"),
        }
    }
    let store = MemoryStore::open(dir.path().join("memory.db"))
        .await
        .unwrap();
    let other = MemoryStore::open(&copy).await.unwrap();
    let access = authority("th_a").read;
    let here = store.handles(&access).await.unwrap();
    assert_eq!(here, other.handles(&access).await.unwrap());
    assert_eq!(here[&a.id], a.handle);
    for reference in [
        here[&a.id].clone(),
        a.id.to_string(),
        a.id.as_str()[..20].to_owned(),
    ] {
        assert_eq!(
            store.resolve_ref(&reference, &access).await.unwrap(),
            Resolved::One(a.id.clone()),
            "{reference}"
        );
    }
    // Two time-sorted ids share their first characters.
    let shared = &a.id.as_str()[..8];
    assert_eq!(&b.id.as_str()[..8], shared);
    match store.resolve_ref(shared, &access).await.unwrap() {
        Resolved::Ambiguous(candidates) => {
            assert!(candidates.contains(&a.id) && candidates.contains(&b.id));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_phase_one_store_migrates_kinds_scopes_tombstones_and_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        MemoryStore::phase_one_migrator().run(&pool).await.unwrap();
        let now = crate::store::ts(Utc::now());
        for (id, category, scope_kind, scope_id, origin, verification, title) in [
            (
                "mem_p",
                "personal",
                "global",
                "global",
                "user_authored",
                "user_stated",
                "Likes tabs",
            ),
            (
                "mem_j",
                "project",
                "project",
                "git:a",
                "agent_proposed",
                "unverified",
                "Run make",
            ),
            (
                "mem_v",
                "project",
                "project",
                "git:a",
                "agent_proposed",
                "verified",
                "Verified fact",
            ),
            (
                "mem_e",
                "experiential",
                "machine",
                "host_a",
                "agent_proposed",
                "unverified",
                "Machine lesson",
            ),
            (
                "mem_w",
                "working",
                "thread",
                "th_a",
                "agent_proposed",
                "unverified",
                "Scratch",
            ),
        ] {
            sqlx::query(
                "INSERT INTO memories (id, category, scope_kind, scope_id, title, body, origin, \
                 status, verification, created_at, updated_at, content_hash) \
                 VALUES (?, ?, ?, ?, ?, '', ?, 'active', ?, ?, ?, ?)",
            )
            .bind(id)
            .bind(category)
            .bind(scope_kind)
            .bind(scope_id)
            .bind(title)
            .bind(origin)
            .bind(verification)
            .bind(&now)
            .bind(&now)
            .bind(crate::model::content_hash(title, ""))
            .execute(&pool)
            .await
            .unwrap();
        }
        // A note the person deleted from machine scope.
        sqlx::query(
            "INSERT INTO memory_tombstones (id, content_hash, scope_kind, scope_id, deleted_at, \
             actor) VALUES ('mem_gone', ?, 'machine', 'host_a', ?, 'you')",
        )
        .bind(crate::model::content_hash("Deleted on this machine", ""))
        .bind(&now)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }
    let store = MemoryStore::open(&path).await.unwrap();
    let get = |id: &str| {
        let store = store.clone();
        let id = MemoryId::new(id);
        async move { read(&store, &id).await }
    };
    let personal = get("mem_p").await;
    assert_eq!(personal.kind, Some(MemoryKind::Preference));
    assert!(personal.accepted);
    let project = get("mem_j").await;
    assert_eq!(project.kind, Some(MemoryKind::Fact));
    assert!(!project.accepted);
    assert!(get("mem_v").await.accepted, "verified counts as accepted");
    let machine = get("mem_e").await;
    assert_eq!(machine.kind, Some(MemoryKind::Lesson));
    assert_eq!(machine.scope.kind, MemoryScopeKind::Global);
    assert_eq!(machine.scope.id, "global");
    assert!(machine.local_only);
    let working = get("mem_w").await;
    assert_eq!(working.kind, None);
    assert_eq!(working.scope.kind, MemoryScopeKind::Thread);
    // The machine tombstone now guards global scope.
    assert!(
        store
            .is_tombstoned(
                &crate::model::content_hash("Deleted on this machine", ""),
                MemoryScopeKind::Global,
                "global"
            )
            .await
            .unwrap()
    );
    let refused = store
        .agent_insert(
            as_suggestion({
                let mut note = agent_note(
                    MemoryScopeKind::Global,
                    "global",
                    "th_a",
                    "Deleted on this machine",
                );
                note.body = String::new();
                note
            }),
            &authority("th_a"),
            "",
            None,
        )
        .await
        .unwrap();
    assert!(
        matches!(refused, AgentWrite::Refused(Refusal::Tombstoned)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn an_injection_recorded_after_a_delete_keeps_no_text() {
    let (_dir, store) = file_store().await;
    let memory = store
        .insert(
            new(
                MemoryScopeKind::Global,
                "global",
                "Prefers short replies",
                "",
            ),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    store.delete(&memory.id, &Actor::User).await.unwrap();
    store
        .record_injections(&[InjectionRecord {
            thread_id: ThreadId::new("th_a"),
            session_key: "th_a:boot:1:0".into(),
            memory_id: memory.id.clone(),
            revision: 1,
            tier: MemoryTier::Core,
            delivery: MemoryDelivery::Prompt,
            tokens: 12,
            reasons: vec!["keyword: short replies".into()],
            turn_id: None,
            at: Utc::now(),
        }])
        .await
        .unwrap();
    let rows = store
        .thread_injections(&ThreadId::new("th_a"), 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "the id-only audit row stays");
    assert!(rows[0].0.reasons.is_empty(), "{rows:?}");
    assert_eq!(rows[0].1, None);
}

#[tokio::test]
async fn every_content_write_moves_the_generation_and_bookkeeping_does_not() {
    let (_dir, store) = file_store().await;
    let mut seen = store.generation();
    let mut moved = |store: &MemoryStore, what: &str| {
        let now = store.generation();
        assert!(now > seen, "{what} did not move the generation");
        seen = now;
    };
    let memory = store
        .insert(
            new(MemoryScopeKind::Global, "global", "Prefers pnpm", ""),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    moved(&store, "insert");
    store
        .update(
            &memory.id,
            Change {
                pinned: Some(true),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();
    moved(&store, "update");
    store
        .update_checked(&memory.id, &Actor::System("retention"), |_| {
            Ok(Some((
                Change {
                    status: Some(MemoryStatus::Archived),
                    ..Change::default()
                },
                "unused".into(),
            )))
        })
        .await
        .unwrap();
    moved(&store, "a checked update");
    store
        .set_thread_disabled(&ThreadId::new("th_a"), true)
        .await
        .unwrap();
    moved(&store, "a thread switch");
    let before = store.generation();
    store.touch(std::slice::from_ref(&memory.id)).await.unwrap();
    store
        .touch_used(std::slice::from_ref(&memory.id))
        .await
        .unwrap();
    store
        .record_injections(&[InjectionRecord {
            thread_id: ThreadId::new("th_a"),
            session_key: "k".into(),
            memory_id: memory.id.clone(),
            revision: 1,
            tier: MemoryTier::Core,
            delivery: MemoryDelivery::Prompt,
            tokens: 1,
            reasons: Vec::new(),
            turn_id: None,
            at: Utc::now(),
        }])
        .await
        .unwrap();
    assert_eq!(store.generation(), before);
    let kept = store
        .delete_checked(&memory.id, &Actor::System("retention"), |_| Ok(false))
        .await
        .unwrap();
    assert!(kept.is_none());
    assert_eq!(store.generation(), before);
    store.delete(&memory.id, &Actor::User).await.unwrap();
    moved(&store, "delete");
}

// ----- review round 1 --------------------------------------------------------

#[tokio::test]
async fn a_supersede_under_the_review_switch_is_a_proposal_and_leaves_the_target_alone() {
    let (_dir, store) = file_store().await;
    for days in [8, 1] {
        let target = saved(&store, "th_other", &format!("Use node {days}")).await;
        last_changed(&store, &target.id, days).await;
        let target = read(&store, &target.id).await;
        // The project wants review: the service sends the note as a suggestion.
        let note = as_suggestion(agent_note(
            MemoryScopeKind::Project,
            "git:a",
            "th_a",
            &format!("Use node {days} plus one"),
        ));
        let suggestion = match store
            .agent_insert(note, &authority("th_a"), "replaced", Some(&target.id))
            .await
            .unwrap()
        {
            AgentWrite::Proposed(suggestion) => suggestion,
            other => panic!("{days} days: {other:?}"),
        };
        assert!(matches!(
            suggestion.proposal,
            Some(MemoryProposal::Update { target: ref id, .. }) if *id == target.id
        ));
        let untouched = read(&store, &target.id).await;
        assert_eq!(untouched.status, MemoryStatus::Active);
        assert!(untouched.superseded_by.is_none() && untouched.valid_to.is_none());
        assert!(untouched.conflicts_with.is_none(), "no half-open pair");
        assert_eq!(untouched.revision, target.revision);
        store
            .review_suggestion(&suggestion.id, Review::Reject, &Actor::User)
            .await
            .unwrap();
        let after = read(&store, &target.id).await;
        assert_eq!(after.status, MemoryStatus::Active);
        assert_eq!(after.title, target.title);
    }
}

#[tokio::test]
async fn a_kind_or_tags_change_to_a_protected_note_is_proposed_and_applied_on_accept() {
    let (_dir, store) = file_store().await;
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let change = AgentChange {
        kind: Some(MemoryKind::Lesson),
        tags: Some(vec!["release".into()]),
        ..AgentChange::default()
    };
    let suggestion = match store
        .agent_update(
            &mine.id,
            change.clone(),
            mine.revision,
            &authority("th_a"),
            "it is a lesson",
        )
        .await
        .unwrap()
    {
        AgentWrite::Proposed(suggestion) => suggestion,
        other => panic!("not a duplicate of the target: {other:?}"),
    };
    match &suggestion.proposal {
        Some(MemoryProposal::Update {
            new_kind,
            tags,
            title,
            body,
            ..
        }) => {
            assert_eq!(*new_kind, Some(MemoryKind::Lesson));
            assert_eq!(tags.as_deref(), Some(&["release".to_owned()][..]));
            assert!(title.is_none() && body.is_none());
        }
        other => panic!("{other:?}"),
    }
    // The same request again is the waiting suggestion, not a second one.
    let again = store
        .agent_update(
            &mine.id,
            change,
            mine.revision,
            &authority("th_a"),
            "it is a lesson",
        )
        .await
        .unwrap();
    assert!(
        matches!(&again, AgentWrite::Duplicate(memory) if memory.id == suggestion.id),
        "{again:?}"
    );
    let accepted = store
        .review_suggestion(&suggestion.id, Review::Accept(None), &Actor::User)
        .await
        .unwrap()
        .memory
        .unwrap();
    assert_eq!(accepted.kind, Some(MemoryKind::Lesson));
    assert_eq!(accepted.tags, vec!["release".to_owned()]);
    assert_eq!(accepted.body, "from main");
}

#[tokio::test]
async fn a_pair_closed_by_an_archive_leaves_nothing_under_review() {
    let (_dir, store) = file_store().await;
    let first = saved(&store, "th_other", "Cache in redis").await;
    last_changed(&store, &first.id, 1).await;
    let sibling = match store
        .agent_update(
            &first.id,
            body("cache in memory"),
            first.revision,
            &authority("th_a"),
            "x",
        )
        .await
        .unwrap()
    {
        AgentWrite::Sibling { memory, .. } => memory,
        other => panic!("{other:?}"),
    };
    assert_eq!(store.status_counts().await.unwrap().needs_review, 2);
    // Its own lineage archives the sibling.
    let archived = store
        .agent_forget(
            &sibling.id,
            sibling.revision,
            &authority("th_a"),
            "wrong",
            ForgetAs::Incorrect,
        )
        .await
        .unwrap();
    assert!(matches!(archived, AgentWrite::Archived(_)), "{archived:?}");
    assert!(read(&store, &first.id).await.conflicts_with.is_none());
    assert!(read(&store, &sibling.id).await.conflicts_with.is_none());
    assert_eq!(store.status_counts().await.unwrap().needs_review, 0);
    // Keep this one on a pair that is no longer open is refused.
    let kept = store.resolve_conflict(&first.id, &Actor::User).await;
    assert!(matches!(kept, Err(MemoryError::Conflict(_))), "{kept:?}");
    assert_eq!(
        read(&store, &sibling.id).await.status,
        MemoryStatus::Archived
    );
}

#[tokio::test]
async fn keep_this_one_needs_the_other_side_in_use_and_pointing_back() {
    let (_dir, store) = file_store().await;
    let first = saved(&store, "th_other", "Logs go to stderr").await;
    last_changed(&store, &first.id, 1).await;
    let sibling = match store
        .agent_update(
            &first.id,
            body("logs go to a file"),
            first.revision,
            &authority("th_a"),
            "x",
        )
        .await
        .unwrap()
    {
        AgentWrite::Sibling { memory, .. } => memory,
        other => panic!("{other:?}"),
    };
    // The person archives one side: the pair closes on both rows.
    store
        .update(
            &sibling.id,
            Change {
                status: Some(MemoryStatus::Archived),
                ..Change::default()
            },
            &Actor::User,
            "archived",
            None,
        )
        .await
        .unwrap();
    assert!(read(&store, &first.id).await.conflicts_with.is_none());
    let kept = store.resolve_conflict(&sibling.id, &Actor::User).await;
    assert!(matches!(kept, Err(MemoryError::Conflict(_))), "{kept:?}");
    assert_eq!(read(&store, &first.id).await.status, MemoryStatus::Active);
}

#[tokio::test]
async fn an_update_from_an_external_turn_proposes_instead_of_pairing() {
    let (_dir, store) = file_store().await;
    let recent = saved(&store, "th_other", "Port 8080").await;
    last_changed(&store, &recent.id, 1).await;
    let mut external = authority("th_a");
    external.external = true;
    let outcome = store
        .agent_update(
            &recent.id,
            body("port 9090, per the blog"),
            recent.revision,
            &external,
            "x",
        )
        .await
        .unwrap();
    assert!(matches!(outcome, AgentWrite::Proposed(_)), "{outcome:?}");
    let target = read(&store, &recent.id).await;
    assert!(target.conflicts_with.is_none());
    assert_eq!(target.body, "body");
    // Outside the window the fix is in place, as for any turn.
    let old = saved(&store, "th_other", "Port 7070").await;
    last_changed(&store, &old.id, 8).await;
    let outcome = store
        .agent_update(&old.id, body("port 7071"), old.revision, &external, "x")
        .await
        .unwrap();
    assert!(matches!(outcome, AgentWrite::Updated(_)), "{outcome:?}");
    // The new words came from a turn that read external content: the note
    // says so, as a new one would (Opus P2-3).
    assert!(read(&store, &old.id).await.external_ctx);
}
