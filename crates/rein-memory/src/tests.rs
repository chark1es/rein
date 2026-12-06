//! Store, search and assembly tests against a real SQLite file.

use std::collections::HashSet;

use chrono::Utc;
use rein_protocol::{
    HarnessKind, MemoryCategory, MemoryDelivery, MemoryFilter, MemoryOrigin, MemoryScopeKind,
    MemoryStatus, MemoryTier, MemoryVerification, ThreadId,
};

use crate::retrieve::{assemble, search};
use crate::store::{Change, DeleteScope, InjectionRecord, NewMemory, ProjectRow};
use crate::{Access, Actor, MemoryError, MemoryStore, ScopeSet};

fn new(kind: MemoryScopeKind, id: &str, title: &str, body: &str) -> NewMemory {
    let category = match kind {
        MemoryScopeKind::Global => MemoryCategory::Personal,
        MemoryScopeKind::Project => MemoryCategory::Project,
        MemoryScopeKind::Thread => MemoryCategory::Working,
        MemoryScopeKind::Machine => MemoryCategory::Experiential,
    };
    NewMemory {
        category,
        scope_kind: kind,
        scope_id: id.into(),
        title: title.into(),
        body: body.into(),
        details: None,
        tags: Vec::new(),
        origin: MemoryOrigin::AgentProposed,
        status: MemoryStatus::Active,
        verification: MemoryVerification::Unverified,
        importance: 3,
        priority: 0,
        pinned: false,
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
        threads: vec!["th_a".into()],
        machine: Some("host_a".into()),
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
            .contains("[core] Always run clippy")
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
async fn a_provisional_project_is_rekeyed_with_its_memories() {
    use crate::project::IdentityKind;
    let (_dir, store) = file_store().await;
    let row = ProjectRow {
        key: "path:abc".into(),
        display_name: "demo".into(),
        last_path: "/w/demo".into(),
        root_commit: None,
        excluded: true,
        kind: Some(IdentityKind::Unborn),
        anchor: Some("/w/demo/.git\01:2:3".into()),
    };
    assert_eq!(store.record_project(&row, "host").await.unwrap(), 0);
    store.set_project_excluded("path:abc", true).await.unwrap();
    store
        .insert(
            new(MemoryScopeKind::Project, "path:abc", "early note", ""),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let before = store.generation();
    assert_eq!(
        store
            .record_project(
                &ProjectRow {
                    key: "git:root".into(),
                    root_commit: Some("root".into()),
                    excluded: false,
                    kind: Some(IdentityKind::Repository),
                    ..row.clone()
                },
                "host",
            )
            .await
            .unwrap(),
        1
    );
    assert!(store.generation() > before, "a re-key invalidates blocks");
    let projects = store.projects().await.unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].0.key, "git:root");
    assert!(projects[0].0.excluded, "the exclusion carried over");
    assert_eq!(projects[0].1, 1);
}

#[tokio::test]
async fn only_an_unborn_repository_with_the_same_anchor_is_rekeyed() {
    use crate::project::IdentityKind;
    let (_dir, store) = file_store().await;
    let base = |key: &str, kind: IdentityKind, anchor: Option<&str>| ProjectRow {
        key: key.into(),
        display_name: "demo".into(),
        last_path: "/w/demo".into(),
        root_commit: None,
        excluded: false,
        kind: Some(kind),
        anchor: anchor.map(str::to_owned),
    };
    let note = |key: &str| new(MemoryScopeKind::Project, key, "early note", "");
    // A plain folder, then a clone at the same path.
    store
        .record_project(&base("path:folder", IdentityKind::Folder, None), "host")
        .await
        .unwrap();
    store
        .insert(note("path:folder"), &Actor::User, "")
        .await
        .unwrap();
    let moved = store
        .record_project(
            &base(
                "git:a",
                IdentityKind::Repository,
                Some("/w/demo/.git\01:1:1"),
            ),
            "host",
        )
        .await
        .unwrap();
    assert_eq!(moved, 0, "a folder's notes never move to a clone");
    // An unborn repository replaced by another repository (another anchor).
    store
        .record_project(
            &base(
                "path:unborn",
                IdentityKind::Unborn,
                Some("/w/demo/.git\01:2:2"),
            ),
            "host",
        )
        .await
        .unwrap();
    store
        .insert(note("path:unborn"), &Actor::User, "")
        .await
        .unwrap();
    let moved = store
        .record_project(
            &base(
                "git:b",
                IdentityKind::Repository,
                Some("/w/demo/.git\01:3:3"),
            ),
            "host",
        )
        .await
        .unwrap();
    assert_eq!(moved, 0, "another repository's first commit moves nothing");
    let keys: Vec<String> = store
        .projects()
        .await
        .unwrap()
        .into_iter()
        .map(|(row, _)| row.key)
        .collect();
    assert!(keys.contains(&"path:folder".to_owned()));
    assert!(keys.contains(&"path:unborn".to_owned()));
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

use crate::store::{Feedback, Review, WriteAuthority, WriteOutcome};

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

/// A token bound to `thread` (child of `parent`, when given) in project
/// `git:a`: it reads its own and its parent's working memory and writes only
/// its own.
fn authority(thread: &str, parent: Option<&str>) -> WriteAuthority {
    let mut threads = vec![thread.to_owned()];
    threads.extend(parent.map(str::to_owned));
    WriteAuthority {
        actor: agent(thread),
        read: Access::Scoped(ScopeSet {
            global: true,
            project: Some("git:a".into()),
            threads,
            machine: Some("host_a".into()),
        }),
        write: ScopeSet {
            global: true,
            project: Some("git:a".into()),
            threads: vec![thread.to_owned()],
            machine: Some("host_a".into()),
        },
        thread_id: Some(ThreadId::new(thread)),
        suggest_only: false,
    }
}

/// A memory the person wrote.
fn persons(kind: MemoryScopeKind, id: &str, title: &str, body: &str) -> NewMemory {
    let mut memory = new(kind, id, title, body);
    memory.origin = MemoryOrigin::UserAuthored;
    memory.verification = MemoryVerification::UserStated;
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

#[tokio::test]
async fn a_child_reads_its_parents_working_memory_but_cannot_change_it() {
    let (_dir, store) = file_store().await;
    let parent = authority("th_parent", None);
    let child = authority("th_child", Some("th_parent"));
    let (note, _) = store
        .agent_insert(
            agent_note(
                MemoryScopeKind::Thread,
                "th_parent",
                "th_parent",
                "Parser plan",
            ),
            &parent,
            "",
        )
        .await
        .unwrap();
    // The child can read it.
    assert!(store.get(&note.id, &child.read).await.unwrap().is_some());
    let update = store
        .agent_update(
            &note.id,
            None,
            Some("rewritten by the child".into()),
            note.revision,
            &child,
            "x",
        )
        .await;
    assert!(
        matches!(update, Err(MemoryError::Forbidden(_))),
        "{update:?}"
    );
    let forget = store
        .agent_forget(&note.id, note.revision, &child, "x")
        .await;
    assert!(
        matches!(forget, Err(MemoryError::Forbidden(_))),
        "{forget:?}"
    );
    let feedback = store
        .agent_feedback(&note.id, Feedback::Incorrect, note.revision, &child, "x")
        .await;
    assert!(
        matches!(feedback, Err(MemoryError::Forbidden(_))),
        "{feedback:?}"
    );
    // Nor can it write there.
    let insert = store
        .agent_insert(
            agent_note(MemoryScopeKind::Thread, "th_parent", "th_child", "Sneaky"),
            &child,
            "",
        )
        .await;
    assert!(
        matches!(insert, Err(MemoryError::Forbidden(_))),
        "{insert:?}"
    );
    let after = store
        .get(&note.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after, note, "the parent's note is untouched");
    // A thread outside the family does not even see it.
    let stranger = authority("th_other", None);
    let missing = store
        .agent_update(&note.id, Some("x".into()), None, 1, &stranger, "x")
        .await;
    assert!(
        matches!(missing, Err(MemoryError::NotFound(_))),
        "{missing:?}"
    );
}

#[tokio::test]
async fn a_pin_between_an_agents_read_and_its_write_is_never_overwritten() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a", None);
    let (note, _) = store
        .agent_insert(
            agent_note(MemoryScopeKind::Project, "git:a", "th_a", "Run make test"),
            &author,
            "",
        )
        .await
        .unwrap();
    // The agent read revision 1; the person pins it while the update waits.
    let pause = store.pause_next_agent_write();
    let pending = tokio::spawn({
        let store = store.clone();
        let author = author.clone();
        let id = note.id.clone();
        async move {
            store
                .agent_update(&id, None, Some("run make check".into()), 1, &author, "x")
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
    let outcome = pending.await.unwrap();
    assert!(
        matches!(outcome, Err(MemoryError::Conflict(_))),
        "{outcome:?}"
    );
    let pinned = store
        .get(&note.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert!(pinned.pinned);
    assert_eq!(pinned.body, "body");

    // Re-read at the new revision: the pinned note becomes a suggestion.
    let (suggestion, outcome) = store
        .agent_update(
            &note.id,
            None,
            Some("run make check".into()),
            pinned.revision,
            &author,
            "x",
        )
        .await
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Suggested);
    assert_eq!(suggestion.status, MemoryStatus::Suggested);
    assert_eq!(
        store
            .get(&note.id, &Access::Everything)
            .await
            .unwrap()
            .unwrap()
            .body,
        "body"
    );
}

#[tokio::test]
async fn a_delete_during_a_pending_remember_is_not_undone() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a", None);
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
    // The agent's remember of the same text passed every check before the
    // person's delete; it must still be refused once it writes.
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
                )
                .await
        }
    });
    pause.reached.notified().await;
    store.delete(&existing.id, &Actor::User).await.unwrap();
    pause.resume.notify_one();
    let outcome = pending.await.unwrap();
    assert!(
        matches!(outcome, Err(MemoryError::Forbidden(_))),
        "{outcome:?}"
    );
    assert_eq!(store.status_counts().await.unwrap().active, 0);
}

#[tokio::test]
async fn identical_concurrent_remembers_save_one_memory() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a", None);
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let store = store.clone();
        let author = author.clone();
        tasks.push(tokio::spawn(async move {
            store
                .agent_insert(
                    agent_note(MemoryScopeKind::Project, "git:a", "th_a", "One fact"),
                    &author,
                    "",
                )
                .await
                .unwrap()
                .1
        }));
    }
    let mut saved = 0;
    for task in tasks {
        if task.await.unwrap() == WriteOutcome::Saved {
            saved += 1;
        }
    }
    assert_eq!(saved, 1);
    assert_eq!(store.status_counts().await.unwrap().active, 1);
}

#[tokio::test]
async fn personal_memory_from_an_agent_is_only_ever_a_suggestion() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a", None);
    let active = store
        .agent_insert(
            agent_note(MemoryScopeKind::Global, "global", "th_a", "Likes tabs"),
            &author,
            "",
        )
        .await;
    assert!(
        matches!(active, Err(MemoryError::Forbidden(_))),
        "{active:?}"
    );
    let mut suggested = agent_note(MemoryScopeKind::Global, "global", "th_a", "Likes tabs");
    suggested.status = MemoryStatus::Suggested;
    suggested.proposal = Some(rein_protocol::MemoryProposal::Create);
    let (_, outcome) = store.agent_insert(suggested, &author, "").await.unwrap();
    assert_eq!(outcome, WriteOutcome::Suggested);
}

#[tokio::test]
async fn accepting_a_title_change_never_reverts_a_later_body_edit() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a", None);
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    // A title-only suggestion against revision 1.
    let (suggestion, outcome) = store
        .agent_update(
            &mine.id,
            Some("Deploys and releases".into()),
            None,
            1,
            &author,
            "clearer",
        )
        .await
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Suggested);
    match &suggestion.proposal {
        Some(rein_protocol::MemoryProposal::Update {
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
    // The person edits the body while the suggestion waits.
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
    let read = store
        .get(&mine.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.title, "Deploys");
    assert_eq!(read.body, "from the release branch");

    // A fresh title suggestion applies the title alone and is consumed.
    let (suggestion, _) = store
        .agent_update(
            &mine.id,
            Some("Deploys and releases".into()),
            None,
            read.revision,
            &author,
            "clearer",
        )
        .await
        .unwrap();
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
            .is_none(),
        "the suggestion is consumed"
    );
}

#[tokio::test]
async fn credentials_are_refused_in_every_stored_text() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a", None);
    let token = fake_token();
    let (note, _) = store
        .agent_insert(
            agent_note(MemoryScopeKind::Project, "git:a", "th_a", "Run make test"),
            &author,
            "",
        )
        .await
        .unwrap();
    let feedback = store
        .agent_feedback(
            &note.id,
            Feedback::Useful,
            note.revision,
            &author,
            &format!("feedback: useful. it needed {token}"),
        )
        .await;
    assert!(
        matches!(feedback, Err(MemoryError::Secret(_))),
        "{feedback:?}"
    );
    let update = store
        .agent_update(
            &note.id,
            None,
            Some("run make check".into()),
            note.revision,
            &author,
            &token,
        )
        .await;
    assert!(matches!(update, Err(MemoryError::Secret(_))), "{update:?}");
    let forget = store
        .agent_forget(&note.id, note.revision, &author, &token)
        .await;
    assert!(matches!(forget, Err(MemoryError::Secret(_))), "{forget:?}");
    let mut detailed = agent_note(MemoryScopeKind::Project, "git:a", "th_a", "Detailed");
    detailed.details = Some(serde_json::json!({"why": token.clone()}));
    let insert = store.agent_insert(detailed, &author, "").await;
    assert!(matches!(insert, Err(MemoryError::Secret(_))), "{insert:?}");
    // The person's own edits are held to the same rule.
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
    for revision in store.revisions(&note.id).await.unwrap() {
        assert!(!revision.reason.contains(&token));
    }
}

#[tokio::test]
async fn deleting_a_memory_removes_the_suggestions_about_it() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a", None);
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let (change, _) = store
        .agent_update(&mine.id, None, Some("from dev".into()), 1, &author, "x")
        .await
        .unwrap();
    let (forget, _) = store
        .agent_forget(&mine.id, 1, &author, "no longer true")
        .await
        .unwrap();
    store.delete(&mine.id, &Actor::User).await.unwrap();
    for id in [&change.id, &forget.id] {
        assert!(store.get(id, &Access::Everything).await.unwrap().is_none());
        assert!(store.revisions(id).await.unwrap().is_empty());
    }
    let hits = search(
        &store,
        &Access::Everything,
        "deploys",
        &MemoryFilter {
            statuses: vec![MemoryStatus::Suggested, MemoryStatus::Active],
            ..MemoryFilter::default()
        },
        10,
    )
    .await
    .unwrap();
    assert!(hits.is_empty(), "no copy of the deleted text is left");
}

/// An agent's suggestion to save a personal memory.
async fn personal_suggestion(store: &MemoryStore, title: &str) -> rein_protocol::Memory {
    let mut suggested = agent_note(MemoryScopeKind::Global, "global", "th_a", title);
    suggested.status = MemoryStatus::Suggested;
    suggested.proposal = Some(rein_protocol::MemoryProposal::Create);
    store
        .agent_insert(suggested, &authority("th_a", None), "")
        .await
        .unwrap()
        .0
}

#[tokio::test]
async fn a_reject_that_loses_to_an_accept_deletes_nothing() {
    let (_dir, store) = file_store().await;
    let suggestion = personal_suggestion(&store, "Likes tabs").await;
    // The reject was decided on a screen showing the suggestion, and is
    // held right before its transaction.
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
    // Another client accepts it first.
    let accepted = store
        .review_suggestion(&suggestion.id, Review::Accept(None), &Actor::User)
        .await
        .unwrap()
        .memory
        .unwrap();
    assert_eq!(accepted.status, MemoryStatus::Active);
    pause.resume.notify_one();
    let rejected = reject.await.unwrap();
    assert!(
        matches!(rejected, Err(MemoryError::Conflict(_))),
        "{rejected:?}"
    );
    let read = store
        .get(&suggestion.id, &Access::Everything)
        .await
        .unwrap()
        .expect("the accepted memory is still there");
    assert_eq!(read.status, MemoryStatus::Active);
    assert!(
        !store
            .is_tombstoned(
                &crate::model::content_hash(&read.title, &read.body),
                MemoryScopeKind::Global,
                "global"
            )
            .await
            .unwrap(),
        "and its text is not tombstoned"
    );
}

#[tokio::test]
async fn an_accept_that_loses_to_a_reject_creates_nothing() {
    let (_dir, store) = file_store().await;
    let suggestion = personal_suggestion(&store, "Likes spaces").await;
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
    let author = authority("th_a", None);
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let (suggestion, outcome) = store
        .agent_forget(&mine.id, mine.revision, &author, "stale")
        .await
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Suggested);
    match &suggestion.proposal {
        Some(rein_protocol::MemoryProposal::Forget {
            target_revision, ..
        }) => assert_eq!(*target_revision, mine.revision),
        other => panic!("{other:?}"),
    }
    // Held between the person's click and the transaction, while the person
    // (in another window) rewrites the memory.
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
    let read = store
        .get(&mine.id, &Access::Everything)
        .await
        .unwrap()
        .expect("the rewritten memory survives");
    assert_eq!(read.body, "from the release branch");
    // Still waiting for the person to decide.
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
    let author = authority("th_a", None);
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let (suggestion, _) = store
        .agent_forget(&mine.id, mine.revision, &author, "stale")
        .await
        .unwrap();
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
    let author = authority("th_a", None);
    let mine = store
        .insert(
            persons(MemoryScopeKind::Project, "git:a", "Deploys", "from main"),
            &Actor::User,
            "",
        )
        .await
        .unwrap();
    let (suggestion, _) = store
        .agent_update(&mine.id, Some("Deploys!".into()), None, 1, &author, "x")
        .await
        .unwrap();
    let refused = store
        .review_suggestion(
            &suggestion.id,
            Review::Accept(Some(Change {
                category: Some(MemoryCategory::Experiential),
                ..Change::default()
            })),
            &Actor::User,
        )
        .await;
    assert!(
        matches!(refused, Err(MemoryError::Invalid(_))),
        "{refused:?}"
    );
    let read = store
        .get(&mine.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.title, "Deploys");
    assert_eq!(read.category, MemoryCategory::Project);
}

#[tokio::test]
async fn agent_feedback_never_changes_personal_memory_on_its_own() {
    let (_dir, store) = file_store().await;
    let author = authority("th_a", None);
    let suggestion = personal_suggestion(&store, "Prefers terse answers").await;
    let accepted = store
        .review_suggestion(&suggestion.id, Review::Accept(None), &Actor::User)
        .await
        .unwrap()
        .memory
        .unwrap();
    assert!(!accepted.pinned && !accepted.origin.is_from_person());
    for verdict in [Feedback::Useful, Feedback::NotUseful] {
        let (memory, outcome) = store
            .agent_feedback(&accepted.id, verdict, accepted.revision, &author, "x")
            .await
            .unwrap();
        assert_eq!(outcome, WriteOutcome::Ignored);
        assert_eq!(memory.revision, accepted.revision);
    }
    let (review, outcome) = store
        .agent_feedback(
            &accepted.id,
            Feedback::Incorrect,
            accepted.revision,
            &author,
            "they now prefer detail",
        )
        .await
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Suggested);
    assert_eq!(review.status, MemoryStatus::Suggested);
    assert!(matches!(
        review.proposal,
        Some(rein_protocol::MemoryProposal::Forget { ref target, .. }) if *target == accepted.id
    ));
    let read = store
        .get(&accepted.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.verification, MemoryVerification::Verified);
    assert_eq!(read.useful_count, 0);
    assert_eq!(read.not_useful_count, 0);
    assert_eq!(read.revision, accepted.revision, "nothing about it changed");
    // Project memory still takes feedback directly.
    let (note, _) = store
        .agent_insert(
            agent_note(MemoryScopeKind::Project, "git:a", "th_a", "Run make"),
            &author,
            "",
        )
        .await
        .unwrap();
    let (disputed, outcome) = store
        .agent_feedback(&note.id, Feedback::Incorrect, note.revision, &author, "x")
        .await
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Saved);
    assert_eq!(disputed.verification, MemoryVerification::Disputed);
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
    // The block went out; the person deletes the memory before the deferred
    // audit runs.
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
    // Bookkeeping leaves prepared blocks alone.
    let before = store.generation();
    store.touch(std::slice::from_ref(&memory.id)).await.unwrap();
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
    // A checked write whose check declines changes nothing.
    let kept = store
        .delete_checked(&memory.id, &Actor::System("retention"), |_| Ok(false))
        .await
        .unwrap();
    assert!(kept.is_none());
    assert_eq!(store.generation(), before);
    store.delete(&memory.id, &Actor::User).await.unwrap();
    moved(&store, "delete");
}
