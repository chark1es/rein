//! Retrieval v2 tests (ADR-241): the lists, the gate, the missing-file
//! guard, the derived index and its backfill, against real SQLite files.

use std::collections::HashSet;
use std::path::Path;

use chrono::Utc;
use rein_protocol::{
    HarnessKind, MemoryDelivery, MemoryFilter, MemoryId, MemoryKind, MemoryOrigin, MemoryScopeKind,
    MemoryStatus, MemoryTier, ThreadId,
};

use super::*;
use crate::store::{AgentWrite, Change, InjectionRecord, NewMemory, WriteAuthority};
use crate::{Access, Actor, MemoryStore, ScopeSet};

const PROJECT: &str = "git:rein";

fn note(scope: MemoryScopeKind, title: &str, body: &str) -> NewMemory {
    NewMemory {
        kind: Some(match scope {
            MemoryScopeKind::Global => MemoryKind::Preference,
            _ => MemoryKind::Fact,
        }),
        scope_kind: scope,
        scope_id: match scope {
            MemoryScopeKind::Global => "global".into(),
            _ => PROJECT.into(),
        },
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

fn project_note(title: &str, body: &str) -> NewMemory {
    note(MemoryScopeKind::Project, title, body)
}

fn access() -> Access {
    Access::Scoped(ScopeSet {
        global: true,
        project: Some(PROJECT.into()),
        aliases: Vec::new(),
        threads: Vec::new(),
    })
}

async fn file_store() -> (tempfile::TempDir, MemoryStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = MemoryStore::open(dir.path().join("memory.db"))
        .await
        .unwrap();
    (dir, store)
}

async fn add(store: &MemoryStore, new: NewMemory) -> Memory {
    store.insert(new, &Actor::User, "").await.unwrap()
}

/// Notes about other things, so IDF has something to be rare against.
async fn filler(store: &MemoryStore, count: usize) {
    let topics = [
        (
            "Release tags are named rein X.Y.Z",
            "The release workflow reads the tag name.",
        ),
        (
            "The relay runs on Coolify",
            "Redeploy after the image is published.",
        ),
        (
            "Phone builds need the release env",
            "Signing secrets live in the tag-only env.",
        ),
        (
            "Biome runs from apps/ui",
            "From the repository root it formats nothing.",
        ),
        (
            "The sidebar groups threads by project",
            "Snoozed threads come back on schedule.",
        ),
        (
            "Usage limits are per account",
            "The footer shows the reset time.",
        ),
        (
            "Skills sync across computers",
            "Encrypted with the relay key.",
        ),
        (
            "Worktrees start from origin/main",
            "Fetch first; a stale base is common.",
        ),
        (
            "Desktop updates are silent on Windows",
            "NSIS installs without a prompt.",
        ),
        (
            "The composer keeps drafts per thread",
            "Drafts survive a reload.",
        ),
        (
            "Titles use Conventional Commits",
            "feat, fix, chore, docs, perf.",
        ),
        (
            "Translations cover four locales",
            "en, zh-CN, es and ja for every string.",
        ),
    ];
    for index in 0..count {
        let (title, body) = topics[index % topics.len()];
        add(store, project_note(&format!("{title} ({index})"), body)).await;
    }
}

async fn inject(store: &MemoryStore, text: &str, root: Option<&Path>) -> Vec<Ranked> {
    let query = QueryContext {
        workspace_root: root,
        ..QueryContext::inject(text)
    };
    retrieve(store, &access(), &query, &MemoryFilter::default(), 20)
        .await
        .unwrap()
}

async fn tool(store: &MemoryStore, text: &str) -> Vec<Ranked> {
    search(store, &access(), text, &MemoryFilter::default(), 10)
        .await
        .unwrap()
}

fn titles(hits: &[Ranked]) -> Vec<String> {
    hits.iter().map(|hit| hit.memory.title.clone()).collect()
}

async fn trigram_hits(store: &MemoryStore, term: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM memory_fts_tri WHERE memory_fts_tri MATCH ?")
        .bind(crate::search::quote(term))
        .fetch_one(store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn database_is_locked_ranks_the_lesson_above_a_pinned_note_edited_today() {
    let (_dir, store) = file_store().await;
    filler(&store, 12).await;
    let mut lesson = project_note(
        "SQLite writes use BEGIN IMMEDIATE",
        "A deferred BEGIN that upgrades to a write after sqlx queued a rollback fails with \
         \"database is locked\" despite busy_timeout. See #324.",
    );
    lesson.origin = MemoryOrigin::UserAuthored;
    let lesson = add(&store, lesson).await;
    // Pinned, by the person, edited just now, and it shares a query word.
    let mut pinned = note(
        MemoryScopeKind::Global,
        "Prefers bun over npm",
        "Use bun for scripts, including the database seed script.",
    );
    pinned.pinned = true;
    pinned.origin = MemoryOrigin::UserAuthored;
    let pinned = add(&store, pinned).await;
    store
        .update(
            &pinned.id,
            Change {
                body: Some("Use bun for every script, the database seed script too.".into()),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();

    let hits = tool(&store, "database is locked").await;
    assert_eq!(hits[0].memory.id, lesson.id, "{:?}", titles(&hits));
    let pinned_at = hits.iter().position(|hit| hit.memory.id == pinned.id);
    assert!(pinned_at.is_none_or(|at| at > 0));
    assert!(
        hits[0]
            .anchors
            .contains(&"error database is locked".to_owned())
    );

    let injected = inject(&store, "database is locked", None).await;
    assert_eq!(titles(&injected), vec!["SQLite writes use BEGIN IMMEDIATE"]);
}

#[tokio::test]
async fn a_vague_prompt_with_no_anchored_or_rare_note_injects_nothing() {
    let (_dir, store) = file_store().await;
    filler(&store, 12).await;
    for index in 0..6 {
        add(
            &store,
            project_note(
                &format!("Store note {index}"),
                "The store keeps tests passing when you fix the failing test first.",
            ),
        )
        .await;
    }
    let injected = inject(&store, "fix the failing test in the store module", None).await;
    assert!(injected.is_empty(), "{:?}", titles(&injected));
    // A search still answers.
    assert!(
        !tool(&store, "fix the failing test in the store module")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn identifiers_find_every_spelling_and_paths_match_by_suffix() {
    let (_dir, store) = file_store().await;
    filler(&store, 12).await;
    let spelled = add(
        &store,
        project_note(
            "Writes queue behind one lock",
            "The memory store takes a writer mutex.",
        ),
    )
    .await;
    let path = add(
        &store,
        project_note(
            "Search candidates are scope-filtered in SQL",
            "See crates/rein-memory/src/store.rs; access is applied before ranking.",
        ),
    )
    .await;
    let snake = add(
        &store,
        project_note("The snooze_test flakes in UTC afternoons", ""),
    )
    .await;

    let hits = tool(&store, "MemoryStore").await;
    assert_eq!(hits[0].memory.id, spelled.id, "{:?}", titles(&hits));
    let hits = tool(&store, "store.rs").await;
    assert_eq!(hits[0].memory.id, path.id, "{:?}", titles(&hits));
    assert_eq!(
        hits[0].anchors,
        vec!["path crates/rein-memory/src/store.rs"]
    );
    let hits = tool(&store, "snoozetest").await;
    assert_eq!(hits[0].memory.id, snake.id, "{:?}", titles(&hits));

    // The anchor alone is evidence enough for the relevant tier.
    let injected = inject(&store, "why does store.rs filter scopes first?", None).await;
    assert_eq!(injected[0].memory.id, path.id);
    // A thread inside crates/rein-memory naming src/store.rs means the same file.
    let query = QueryContext {
        cwd_rel: Some("crates/rein-memory"),
        ..QueryContext::inject("look at src/store.rs")
    };
    let hits = retrieve(&store, &access(), &query, &MemoryFilter::default(), 20)
        .await
        .unwrap();
    assert_eq!(hits[0].memory.id, path.id);
}

#[tokio::test]
async fn the_gate_caps_items_cuts_weak_ones_and_skips_what_the_session_has() {
    let (_dir, store) = file_store().await;
    filler(&store, 12).await;
    let mut ids = Vec::new();
    for index in 0..7 {
        let memory = add(
            &store,
            project_note(
                &format!("Fact {index} about apps/ui/src/features/memory/MemoryPage{index}.tsx"),
                &format!("Component number {index} names apps/ui/src/features/memory/MemoryPage{index}.tsx"),
            ),
        )
        .await;
        ids.push(memory);
    }
    let prompt = (0..7)
        .map(|index| format!("apps/ui/src/features/memory/MemoryPage{index}.tsx"))
        .collect::<Vec<_>>()
        .join(" ");
    let injected = inject(&store, &prompt, None).await;
    assert_eq!(injected.len(), RELEVANT_MAX_ITEMS);

    let already: HashSet<(MemoryId, u32)> = injected
        .iter()
        .map(|hit| (hit.memory.id.clone(), hit.memory.revision))
        .collect();
    let query = QueryContext {
        already: Some(&already),
        ..QueryContext::inject(&prompt)
    };
    let next = retrieve(&store, &access(), &query, &MemoryFilter::default(), 20)
        .await
        .unwrap();
    assert_eq!(next.len(), 2, "only the two not sent yet");
    assert!(
        next.iter()
            .all(|hit| !already.contains(&(hit.memory.id.clone(), hit.memory.revision)))
    );

    // A prompt starting with / is a command: no retrieval.
    assert!(
        inject(&store, &format!("/compact {prompt}"), None)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn at_most_two_items_share_one_anchor_set() {
    let (_dir, store) = file_store().await;
    filler(&store, 12).await;
    for index in 0..4 {
        add(
            &store,
            project_note(
                &format!("Variant {index} of the same advice"),
                "Edit crates/rein-daemon/src/memory/service.rs only at the call site.",
            ),
        )
        .await;
    }
    let injected = inject(&store, "crates/rein-daemon/src/memory/service.rs", None).await;
    assert_eq!(injected.len(), SAME_ANCHORS_MAX, "{:?}", titles(&injected));
}

#[tokio::test]
async fn only_the_newer_side_of_an_open_pair_and_no_superseded_note_is_injected() {
    let (_dir, store) = file_store().await;
    filler(&store, 12).await;
    let older = add(
        &store,
        project_note("Run tests with cargo nextest", "`cargo nextest run`"),
    )
    .await;
    let newer = add(
        &store,
        project_note("Run tests with cargo test", "`cargo nextest run` is gone"),
    )
    .await;
    for (from, to) in [(&older, &newer), (&newer, &older)] {
        sqlx::query("UPDATE memories SET conflicts_with = ? WHERE id = ?")
            .bind(to.id.as_str())
            .bind(from.id.as_str())
            .execute(store.pool())
            .await
            .unwrap();
    }
    let replaced = add(
        &store,
        project_note(
            "Nextest needs a config",
            "`cargo nextest run` reads .config",
        ),
    )
    .await;
    store
        .update(
            &replaced.id,
            Change {
                status: Some(MemoryStatus::Superseded),
                superseded_by: Some(Some(newer.id.clone())),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();
    let injected = inject(&store, "cargo nextest", None).await;
    assert_eq!(titles(&injected), vec!["Run tests with cargo test"]);
    // A search shows both sides.
    assert_eq!(tool(&store, "cargo nextest").await.len(), 2);
    // The entry names the other side.
    let block = assemble(Vec::new(), injected, &HashSet::new(), 800, 1000)
        .block
        .unwrap();
    assert!(
        block.contains(&format!(
            "(conflicts with {})",
            crate::handles::handle(&older.id)
        )),
        "{block}"
    );
}

#[tokio::test]
async fn the_missing_file_guard_follows_dl06() {
    let (_dir, store) = file_store().await;
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join("src")).unwrap();
    std::fs::write(repo.path().join("src/new_name.rs"), "").unwrap();
    filler(&store, 12).await;

    // An unpinned project note whose only repository path is gone.
    let gone = add(
        &store,
        project_note(
            "Parser lives in src/old_parser.rs",
            "Edit src/old_parser.rs for grammar changes.",
        ),
    )
    .await;
    let injected = inject(&store, "change src/old_parser.rs", Some(repo.path())).await;
    assert!(injected.is_empty(), "{:?}", titles(&injected));
    let flagged = store
        .get(&gone.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert!(
        flagged.files_missing_at.is_some(),
        "the guard flags it for the Memory page"
    );
    // Without a workspace root there is no guard.
    assert_eq!(
        inject(&store, "change src/old_parser.rs", None).await.len(),
        1
    );

    // A rename: one path gone, one present → still injected.
    let rename = add(
        &store,
        project_note(
            "src/old_name.rs became src/new_name.rs",
            "Imports moved with it.",
        ),
    )
    .await;
    let injected = inject(&store, "where is src/old_name.rs now", Some(repo.path())).await;
    assert_eq!(injected[0].memory.id, rename.id);

    // A global note naming a repository path is never checked.
    let global = add(
        &store,
        note(
            MemoryScopeKind::Global,
            "Prefers edits in src/elsewhere.rs",
            "Keep diffs small there.",
        ),
    )
    .await;
    let injected = inject(&store, "touch src/elsewhere.rs", Some(repo.path())).await;
    assert_eq!(injected[0].memory.id, global.id);
    let read = store
        .get(&global.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert!(read.files_missing_at.is_none());

    // The file comes back: the flag clears and the note is injected again.
    std::fs::write(repo.path().join("src/old_parser.rs"), "").unwrap();
    let injected = inject(&store, "change src/old_parser.rs", Some(repo.path())).await;
    assert_eq!(injected[0].memory.id, gone.id);
    let cleared = store
        .get(&gone.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert!(cleared.files_missing_at.is_none());

    // Generated dirs and home paths are not eligible: never dropped.
    let built = add(&store, project_note("The binary is target/debug/reind", "")).await;
    let injected = inject(&store, "run target/debug/reind", Some(repo.path())).await;
    assert_eq!(injected[0].memory.id, built.id);
}

#[tokio::test]
async fn core_keeps_a_pinned_home_path_note_and_marks_flagged_notes_out_of_date() {
    let (_dir, store) = file_store().await;
    let repo = tempfile::tempdir().unwrap();
    let mut secrets = project_note(
        "Release signing files",
        "They live in ~/.rein-release-secrets/keys.json on the Mac.",
    );
    secrets.pinned = true;
    let secrets = add(&store, secrets).await;
    let mut flagged = project_note("Config loads from crates/gone/src/config.rs", "");
    flagged.origin = MemoryOrigin::UserAuthored;
    let flagged = add(&store, flagged).await;
    // The guard may have flagged it while it was a relevant candidate.
    sqlx::query("UPDATE memories SET files_missing_at = ? WHERE id = ?")
        .bind(crate::store::ts(Utc::now()))
        .bind(flagged.id.as_str())
        .execute(store.pool())
        .await
        .unwrap();
    // A pinned note is never stat'ed, even as a relevant candidate.
    inject(
        &store,
        "keys.json signing ~/.rein-release-secrets/keys.json",
        Some(repo.path()),
    )
    .await;
    let core = store.core_candidates(&access(), 50).await.unwrap();
    let ids: Vec<&MemoryId> = core.iter().map(|memory| &memory.id).collect();
    assert!(
        ids.contains(&&secrets.id) && ids.contains(&&flagged.id),
        "core never filters"
    );
    let assembly = assemble(core, Vec::new(), &HashSet::new(), 800, 0);
    let block = assembly.block.unwrap();
    assert!(
        block.contains("Config loads from crates/gone/src/config.rs (project · by you · ")
            && block.contains("(may be out of date: a file it names is gone)"),
        "{block}"
    );
    assert_eq!(block.matches("may be out of date").count(), 1, "{block}");
    let read = store
        .get(&secrets.id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert!(read.files_missing_at.is_none());
}

#[tokio::test]
async fn idf_follows_the_formula_in_a_five_note_project() {
    let (_dir, store) = file_store().await;
    for (title, body) in [
        ("Store keeps a writer lock", "store"),
        ("Store reads use the pool", "store"),
        ("Store migrations are additive", "store"),
        ("Store has a generation counter", "store"),
        (
            "Store backfill resumes",
            "uses crates/rein-memory/src/backfill.rs",
        ),
    ] {
        add(&store, project_note(title, body)).await;
    }
    let only_project = Access::Scoped(ScopeSet {
        global: false,
        project: Some(PROJECT.into()),
        aliases: Vec::new(),
        threads: Vec::new(),
    });
    let (notes, df) = term_stats(&store, &only_project, &["store".into(), "backfill".into()])
        .await
        .unwrap();
    assert_eq!((notes, df.clone()), (5, vec![5, 1]));
    let built = plan(&store, &only_project, "store backfill", Mode::Inject)
        .await
        .unwrap();
    // N < 8: no term is cut as too common, even one in every note.
    assert_eq!(built.terms.len(), 2);
    assert!((built.terms[0].idf - crate::rank::idf(5, 5)).abs() < 1e-12);
    assert!((built.terms[1].idf - (1.0_f64 + 4.5 / 1.5).ln()).abs() < 1e-12);
    // Words alone cannot clear the gate at this size; the anchor can.
    let query = QueryContext::inject("store backfill");
    let hits = retrieve(&store, &only_project, &query, &MemoryFilter::default(), 20)
        .await
        .unwrap();
    assert!(hits.is_empty());
    let query = QueryContext::inject("store backfill.rs");
    let hits = retrieve(&store, &only_project, &query, &MemoryFilter::default(), 20)
        .await
        .unwrap();
    assert_eq!(titles(&hits), vec!["Store backfill resumes"]);
    // A search for a word in every note still answers.
    let hits = search(&store, &only_project, "store", &MemoryFilter::default(), 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 5);
}

#[tokio::test]
async fn high_df_terms_are_dropped_from_prompts_but_not_from_lone_searches() {
    let (_dir, store) = file_store().await;
    for index in 0..10 {
        add(
            &store,
            project_note(&format!("Memory note {index}"), "memory"),
        )
        .await;
    }
    let built = plan(&store, &access(), "memory zebra", Mode::Inject)
        .await
        .unwrap();
    let kept: Vec<&str> = built
        .terms
        .iter()
        .map(|term| term.term.raw.as_str())
        .collect();
    assert_eq!(kept, vec!["zebra"]);
    let built = plan(&store, &access(), "memory zebra", Mode::Tool)
        .await
        .unwrap();
    assert_eq!(built.terms.len(), 2);
    assert_eq!(tool(&store, "memory").await.len(), 10);
}

#[tokio::test]
async fn document_frequencies_follow_every_write() {
    let (_dir, store) = file_store().await;
    let first = add(&store, project_note("Zebra crossings", "zebra")).await;
    let keys = ["zebra".to_owned()];
    assert_eq!(
        term_stats(&store, &access(), &keys).await.unwrap(),
        (1, vec![1])
    );
    add(&store, project_note("Zebra stripes", "")).await;
    add(&store, note(MemoryScopeKind::Global, "Likes zebras", "")).await;
    let mut suggested = project_note("Zebra suggestion", "");
    suggested.status = MemoryStatus::Suggested;
    add(&store, suggested).await;
    assert_eq!(
        term_stats(&store, &access(), &keys).await.unwrap(),
        (3, vec![3])
    );
    store
        .update(
            &first.id,
            Change {
                title: Some("Horse crossings".into()),
                body: Some("horse".into()),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        term_stats(&store, &access(), &keys).await.unwrap(),
        (3, vec![2])
    );
    store.delete(&first.id, &Actor::User).await.unwrap();
    assert_eq!(
        term_stats(&store, &access(), &keys).await.unwrap(),
        (2, vec![2])
    );
    // A recount from scratch agrees with the deltas.
    store.forget_term_stats();
    assert_eq!(
        term_stats(&store, &access(), &keys).await.unwrap(),
        (2, vec![2])
    );
}

#[tokio::test]
async fn a_count_abandoned_at_the_deadline_still_finishes() {
    let (_dir, store) = file_store().await;
    filler(&store, 30).await;
    store.forget_term_stats();
    // The turn gives up at once; the count goes on without it.
    let gave_up = tokio::time::timeout(
        std::time::Duration::from_micros(1),
        term_stats(&store, &access(), &["relay".into()]),
    )
    .await;
    assert!(gave_up.is_err(), "the count took no time at all");
    for _ in 0..200 {
        if store
            .stats
            .lookup(&scope_keys(&access()), &["relay".into()])
            .is_some()
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the abandoned count never finished");
}

#[tokio::test]
async fn counting_needs_no_writer_lock_and_drops_a_count_a_commit_overtook() {
    let (_dir, store) = file_store().await;
    filler(&store, 20).await;
    store.forget_term_stats();
    // A write in progress holds the writer lock; counting does not wait
    // for it (and so never makes a write wait).
    {
        let _write = store.begin_write().await.unwrap();
        let counted = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            term_stats(&store, &access(), &["relay".into()]),
        )
        .await;
        assert!(matches!(counted, Ok(Ok((20, _)))), "{counted:?}");
    }
    // A count that a commit to its scope overtook is thrown away.
    let key = ScopeKey::Scope(MemoryScopeKind::Project, PROJECT.into());
    store.forget_term_stats();
    let seen = store.stats.snapshot(&key);
    add(&store, project_note("Zebra crossings", "")).await;
    assert!(!store.stats.keep(&key, seen, ScopeStats::default()));
    // So is one taken while a commit is between begin and finish.
    let seen = store.stats.snapshot(&key);
    let delta = Delta {
        scope: (MemoryScopeKind::Project, PROJECT.into()),
        sign: 1,
        terms: HashSet::new(),
    };
    store.stats.begin(std::slice::from_ref(&delta), true);
    assert!(!store.stats.keep(&key, seen, ScopeStats::default()));
    store
        .stats
        .finish(std::slice::from_ref(&delta), true, false);
    let seen = store.stats.snapshot(&key);
    assert!(store.stats.keep(&key, seen, ScopeStats::default()));
}

#[tokio::test]
async fn a_common_anchor_ranks_but_does_not_open_the_gate() {
    let (_dir, store) = file_store().await;
    let topics = [
        "relay", "sidebar", "composer", "release", "phone", "update", "worktree", "terminal",
        "preview", "schedule", "subagent", "provider", "harness", "token", "session", "journal",
        "rewind", "handoff", "footer", "picker",
    ];
    for (index, topic) in topics.iter().enumerate() {
        add(
            &store,
            project_note(
                &format!("The {topic} keeps its state per thread"),
                &format!(
                    "Lesson about the {topic}. Verified with `cargo test -p rein-crate{index}` \
                     and crates/rein-crate{index}/src/{topic}.rs."
                ),
            ),
        )
        .await;
    }
    for prompt in [
        "run cargo test and fix whatever fails",
        "`cargo test` is slow today",
        "write a haiku, then run `cargo test`",
    ] {
        let injected = inject(&store, prompt, None).await;
        assert!(injected.is_empty(), "{prompt}: {:?}", titles(&injected));
    }
    // A search still ranks them, and a rare anchor in the same prompt still
    // opens the gate for its own note.
    assert!(!tool(&store, "cargo test").await.is_empty());
    let injected = inject(
        &store,
        "`cargo test` fails in crates/rein-crate6/src/worktree.rs",
        None,
    )
    .await;
    assert_eq!(
        titles(&injected),
        vec!["The worktree keeps its state per thread"]
    );
}

#[tokio::test]
async fn editing_and_archiving_a_note_removes_its_trigram_rows() {
    let (_dir, store) = file_store().await;
    let memory = add(&store, project_note("SnoozeWidget renders twice", "")).await;
    assert_eq!(trigram_hits(&store, "snoozewidget").await, 1);
    store
        .update(
            &memory.id,
            Change {
                title: Some("OtherThing renders twice".into()),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();
    assert_eq!(trigram_hits(&store, "snoozewidget").await, 0);
    assert_eq!(trigram_hits(&store, "otherthing").await, 1);
    store
        .update(
            &memory.id,
            Change {
                status: Some(MemoryStatus::Archived),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();
    assert_eq!(trigram_hits(&store, "otherthing").await, 0);
    // Restored, it is back; deleted, it is gone with its anchors.
    store
        .update(
            &memory.id,
            Change {
                status: Some(MemoryStatus::Active),
                body: Some("see apps/ui/src/Other.tsx".into()),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();
    assert_eq!(trigram_hits(&store, "otherthing").await, 1);
    assert_eq!(
        trigram_hits(&store, "other.tsx").await,
        1,
        "anchors are searchable too"
    );
    store.delete(&memory.id, &Actor::User).await.unwrap();
    assert_eq!(trigram_hits(&store, "otherthing").await, 0);
    let anchors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_anchors")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(anchors, 0);
}

/// Wipes every derived row, as a store that took 0004 before any note was
/// derived would look.
async fn forget_derived(store: &MemoryStore) {
    for statement in [
        "DELETE FROM memory_anchors",
        "DELETE FROM memory_fts_tri",
        "DELETE FROM memory_meta WHERE key LIKE 'retrieval%'",
    ] {
        sqlx::query(statement).execute(store.pool()).await.unwrap();
    }
    // Clearing search_text fires the triggers, which re-add trigram rows
    // with empty forms; delete those again.
    sqlx::query("UPDATE memories SET search_text = ''")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM memory_fts_tri")
        .execute(store.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_backfill_resumes_after_an_interruption_and_is_idempotent() {
    let (_dir, store) = file_store().await;
    let total = crate::backfill::BATCH as usize + 50;
    for index in 0..total {
        add(
            &store,
            project_note(&format!("Note {index} about MemoryStore{index}Z"), ""),
        )
        .await;
    }
    let before = tool(&store, "memorystore7z").await;
    assert_eq!(before.len(), 1);
    forget_derived(&store).await;
    assert_eq!(trigram_hits(&store, "memorystore7z").await, 0);

    // One batch, then "the computer sleeps".
    let first = crate::backfill::run(&store, Some(1)).await.unwrap();
    assert_eq!(
        first,
        crate::backfill::Progress {
            notes: crate::backfill::BATCH as u64,
            done: false
        }
    );
    let derived: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memories WHERE search_text <> ''")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(derived, crate::backfill::BATCH);
    // The next run picks up where it stopped.
    let second = crate::backfill::run(&store, None).await.unwrap();
    assert_eq!(
        second,
        crate::backfill::Progress {
            notes: 50,
            done: true
        }
    );
    let third = crate::backfill::run(&store, None).await.unwrap();
    assert_eq!(
        third,
        crate::backfill::Progress {
            notes: 0,
            done: true
        }
    );
    let derived: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memories WHERE search_text <> ''")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(derived, total as i64);
    let after = tool(&store, "memorystore7z").await;
    assert_eq!(after[0].memory.id, before[0].memory.id);
    assert_eq!(trigram_hits(&store, "memorystore7z").await, 1);
    // Running a batch twice changes nothing.
    sqlx::query("DELETE FROM memory_meta")
        .execute(store.pool())
        .await
        .unwrap();
    crate::backfill::run(&store, None).await.unwrap();
    let anchors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_anchors")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        anchors, total as i64,
        "one symbol anchor each, no duplicates"
    );
    assert_eq!(trigram_hits(&store, "memorystore7z").await, 1);
}

#[tokio::test]
async fn a_phase_one_store_gets_identifier_forms_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
        MemoryStore::phase_one_migrator().run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO memories (id, category, scope_kind, scope_id, title, body, origin, \
             status, verification, created_at, updated_at, content_hash) VALUES \
             ('mem_p1', 'project', 'project', ?, 'The snooze_test flakes', \
             'See crates/rein-daemon/src/threads.rs', 'agent_proposed', 'active', 'unverified', \
             '2026-11-01T00:00:00Z', '2026-11-01T00:00:00Z', 'h')",
        )
        .bind(PROJECT)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }
    let store = MemoryStore::open(&path).await.unwrap();
    assert_eq!(
        titles(&tool(&store, "snoozetest").await),
        vec!["The snooze_test flakes"]
    );
    assert_eq!(
        titles(&tool(&store, "threads.rs").await),
        vec!["The snooze_test flakes"]
    );
}

#[tokio::test]
async fn injection_and_read_counts_never_change_rank() {
    let (_dir, store) = file_store().await;
    filler(&store, 36).await;
    let a = add(
        &store,
        project_note("Zebra deploys on Fridays", "zebra deploy"),
    )
    .await;
    let b = add(
        &store,
        project_note("Zebra deploys need a tag", "zebra deploy"),
    )
    .await;
    let order = |hits: Vec<Ranked>| -> Vec<MemoryId> {
        hits.into_iter().map(|hit| hit.memory.id).collect()
    };
    let before = order(tool(&store, "zebra deploys").await);
    let loser = if before[0] == a.id { &b } else { &a };
    let records: Vec<InjectionRecord> = (0..50)
        .map(|_| InjectionRecord {
            thread_id: ThreadId::new("th_x"),
            session_key: "th_x:1".into(),
            memory_id: loser.id.clone(),
            revision: 1,
            tier: MemoryTier::Relevant,
            delivery: MemoryDelivery::Prompt,
            tokens: 10,
            reasons: Vec::new(),
            turn_id: None,
            at: Utc::now(),
        })
        .collect();
    store.record_injections(&records).await.unwrap();
    store.touch(std::slice::from_ref(&loser.id)).await.unwrap();
    assert_eq!(order(tool(&store, "zebra deploys").await), before);
    assert_eq!(order(inject(&store, "zebra deploys", None).await), before);
}

fn agent(thread: &str) -> WriteAuthority {
    WriteAuthority {
        actor: Actor::Agent {
            harness: HarnessKind::ClaudeCode,
            thread_id: ThreadId::new(thread),
        },
        read: access(),
        write: ScopeSet {
            global: true,
            project: Some(PROJECT.into()),
            aliases: Vec::new(),
            threads: Vec::new(),
        },
        thread_id: Some(ThreadId::new(thread)),
        lineage: vec![thread.to_owned()],
        external: false,
        suggest_only: false,
    }
}

#[tokio::test]
async fn near_duplicates_count_shared_anchors() {
    let (_dir, store) = file_store().await;
    let author = agent("th_a");
    let mut first = project_note(
        "Rebuild the search index",
        "Run `cargo xtask index` after editing crates/rein-memory/src/store.rs",
    );
    first.origin = MemoryOrigin::AgentProposed;
    let first = match store.agent_insert(first, &author, "", None).await.unwrap() {
        AgentWrite::Created { memory, .. } => memory,
        other => panic!("{other:?}"),
    };
    // Same title, same anchors, other words: T = 1, A = 1 → refused. With
    // A = 0 it would score 0.6 and be saved with advice.
    let restated = project_note(
        "Rebuild the search index",
        "Whenever crates/rein-memory/src/store.rs changes, `cargo xtask index` must run again",
    );
    match store
        .agent_insert(restated, &author, "", None)
        .await
        .unwrap()
    {
        AgentWrite::Similar(candidates) => assert_eq!(candidates[0].id, first.id),
        other => panic!("{other:?}"),
    }
    // Three of five title words and the same anchors: 0.6·0.6 + 0.4·1 = 0.76,
    // saved with the first note as advice. Without the anchor term it would
    // be 0.36 and nothing would be said.
    let neighbour = project_note(
        "Rebuild the docs index",
        "crates/rein-memory/src/store.rs feeds `cargo xtask index` as well",
    );
    match store
        .agent_insert(neighbour, &author, "", None)
        .await
        .unwrap()
    {
        AgentWrite::Created { similar, .. } => {
            let ids: Vec<&MemoryId> = similar.iter().map(|memory| &memory.id).collect();
            assert_eq!(ids, vec![&first.id]);
        }
        other => panic!("{other:?}"),
    }
    let a = crate::anchors::extract(
        "Run `cargo xtask index` after editing crates/rein-memory/src/store.rs",
    );
    let b = crate::anchors::extract("crates/rein-memory/src/store.rs feeds `cargo xtask index`");
    assert_eq!(crate::anchors::jaccard(&a, &b), 1.0);
}

#[tokio::test]
async fn the_title_index_lists_recent_non_core_project_notes() {
    let (_dir, store) = file_store().await;
    let mut pinned = project_note("Pinned is core", "");
    pinned.pinned = true;
    add(&store, pinned).await;
    let mut mine = project_note("Mine is core", "");
    mine.origin = MemoryOrigin::UserAuthored;
    add(&store, mine).await;
    add(
        &store,
        note(MemoryScopeKind::Global, "Global is not listed", ""),
    )
    .await;
    let old = add(&store, project_note("Old agent note", "")).await;
    let fresh = add(&store, project_note("Fresh agent note", "")).await;
    let replaced = add(&store, project_note("Replaced agent note", "")).await;
    store
        .update(
            &replaced.id,
            Change {
                status: Some(MemoryStatus::Superseded),
                superseded_by: Some(Some(fresh.id.clone())),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();
    store
        .touch_used(std::slice::from_ref(&old.id))
        .await
        .unwrap();
    for index in 0..30 {
        add(&store, project_note(&format!("Filler {index}"), "")).await;
    }
    let index = title_index(&store, &access(), &HashSet::new())
        .await
        .unwrap();
    let listed = titles_of(&index);
    assert!(listed.len() <= crate::budget::INDEX_MAX_ITEMS);
    let cost: u32 = index.iter().map(index_line_tokens).sum();
    assert!(cost <= crate::budget::INDEX_MAX_TOKENS);
    for absent in [
        "Pinned is core",
        "Mine is core",
        "Global is not listed",
        "Replaced agent note",
    ] {
        assert!(
            !listed.contains(&absent.to_owned()),
            "{absent} in {listed:?}"
        );
    }
    assert!(
        listed.iter().all(|title| title.starts_with("Filler"))
            || listed.contains(&"Fresh agent note".to_owned())
    );
}

/// Pinning or editing the older side of an open pair moves its
/// `updated_at`; neither core nor the title index shows it then, only the
/// newer side (B9).
#[tokio::test]
async fn an_edited_or_pinned_older_side_stays_out_of_core_and_the_index() {
    let (_dir, store) = file_store().await;
    let older = add(&store, project_note("Deploy from main", "older side")).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let newer = add(&store, project_note("Deploy from release", "newer side")).await;
    for (from, to) in [(&older, &newer), (&newer, &older)] {
        sqlx::query("UPDATE memories SET conflicts_with = ? WHERE id = ?")
            .bind(to.id.as_str())
            .bind(from.id.as_str())
            .execute(store.pool())
            .await
            .unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    // An edit to the older side: now the most recently changed.
    store
        .update(
            &older.id,
            Change {
                body: Some("older side, edited".into()),
                ..Change::default()
            },
            &Actor::User,
            "",
            None,
        )
        .await
        .unwrap();
    let index = title_index(&store, &access(), &HashSet::new())
        .await
        .unwrap();
    assert_eq!(titles_of(&index), vec!["Deploy from release"]);
    // Pinned: core-eligible, but still the older side.
    store
        .update(
            &older.id,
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
    let core = store.core_candidates(&access(), 50).await.unwrap();
    assert!(
        !core.iter().any(|memory| memory.id == older.id),
        "{:?}",
        titles_of(&core)
    );
}

/// A project merged into this one reads as it in the index too (ADR-247).
#[tokio::test]
async fn the_title_index_reads_merged_projects() {
    let (_dir, store) = file_store().await;
    let mut merged = project_note("Merged project note", "");
    merged.scope_id = "git:merged".into();
    add(&store, merged).await;
    add(&store, project_note("Head project note", "")).await;
    let mut other = project_note("Unrelated project note", "");
    other.scope_id = "git:other".into();
    add(&store, other).await;
    let access = Access::Scoped(ScopeSet {
        global: true,
        project: Some(PROJECT.into()),
        aliases: vec!["git:merged".into()],
        threads: Vec::new(),
    });
    let mut listed = titles_of(&title_index(&store, &access, &HashSet::new()).await.unwrap());
    listed.sort();
    assert_eq!(listed, vec!["Head project note", "Merged project note"]);
    assert!(
        title_index(&store, &Access::Everything, &HashSet::new())
            .await
            .unwrap()
            .is_empty()
    );
}

/// A project-scoped search (what `memory_search{scope: project}` sends:
/// the scope kind, no exact key) finds a note only a merged project holds,
/// and no global note (B10).
#[tokio::test]
async fn a_project_scoped_search_reads_merged_projects() {
    let (_dir, store) = file_store().await;
    let mut merged = project_note("Zeppelin builds use the hangar cache", "");
    merged.scope_id = "git:merged".into();
    add(&store, merged).await;
    add(
        &store,
        note(MemoryScopeKind::Global, "Zeppelin trivia is global", ""),
    )
    .await;
    let access = Access::Scoped(ScopeSet {
        global: true,
        project: Some(PROJECT.into()),
        aliases: vec!["git:merged".into()],
        threads: Vec::new(),
    });
    let filter = MemoryFilter {
        scopes: vec![MemoryScopeKind::Project],
        ..MemoryFilter::default()
    };
    let hits = search(&store, &access, "zeppelin", &filter, 10)
        .await
        .unwrap();
    assert_eq!(titles(&hits), vec!["Zeppelin builds use the hangar cache"]);
}

fn titles_of(memories: &[Memory]) -> Vec<String> {
    memories.iter().map(|memory| memory.title.clone()).collect()
}

#[tokio::test]
async fn core_is_split_between_project_and_global() {
    let (_dir, store) = file_store().await;
    for index in 0..10 {
        let mut memory = project_note(&format!("Project core {index}"), &"word ".repeat(30));
        memory.pinned = true;
        add(&store, memory).await;
    }
    let mut global = note(MemoryScopeKind::Global, "Global core", &"word ".repeat(30));
    global.origin = MemoryOrigin::UserAuthored;
    add(&store, global).await;
    let core = store.core_candidates(&access(), 50).await.unwrap();
    let assembly = assemble(core, Vec::new(), &HashSet::new(), 400, 0);
    let used: u32 = assembly.chosen.iter().map(|item| item.tokens).sum();
    assert!(used <= 400);
    assert!(
        assembly
            .chosen
            .iter()
            .any(|item| item.memory.title == "Global core"),
        "ten pinned project notes cannot take the global share"
    );
}

/// Inserts `count` notes in one transaction, the way the store derives them.
async fn bulk(store: &MemoryStore, count: usize) {
    let words = [
        "relay", "daemon", "sidebar", "composer", "release", "phone", "update", "worktree",
        "terminal", "preview", "schedule", "subagent", "provider", "harness", "token", "session",
        "journal", "rewind", "handoff", "footer", "picker", "skills", "secrets", "vault", "sync",
    ];
    let mut tx = store.pool().begin().await.unwrap();
    let now = crate::store::ts(Utc::now());
    for index in 0..count {
        let a = words[index % words.len()];
        let b = words[(index / words.len()) % words.len()];
        let c = words[(index * 7 + 3) % words.len()];
        let title = format!("The {a} {b} note {index}");
        let body = format!(
            "When the {a} talks to the {b}, check crates/rein-{c}/src/{a}_{index}.rs and run \
             `cargo test -p rein-{c}`. {b}{index}Handler owns it."
        );
        let scope = if index % 5 == 0 { "global" } else { PROJECT };
        let kind = if index % 5 == 0 { "global" } else { "project" };
        let id = MemoryId::generate();
        let derived = crate::backfill::derive(&title, &body, &[]);
        crate::backfill::write_anchors(&mut tx, &id, &derived.anchors)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO memories (id, category, kind, scope_kind, scope_id, title, body, origin, \
             status, verification, created_at, updated_at, content_hash, search_text) VALUES \
             (?, 'project', 'fact', ?, ?, ?, ?, 'agent_proposed', 'active', 'unverified', ?, ?, ?, ?)",
        )
        .bind(id.as_str())
        .bind(kind)
        .bind(scope)
        .bind(&title)
        .bind(&body)
        .bind(&now)
        .bind(&now)
        .bind(crate::model::content_hash(&title, &body))
        .bind(&derived.search_text)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    store.forget_term_stats();
}

#[tokio::test]
async fn a_query_on_a_ten_thousand_note_store_fits_the_turn_deadline() {
    let (_dir, store) = file_store().await;
    bulk(&store, 10_000).await;
    let prompts = [
        "why does the relay daemon drop crates/rein-sync/src/relay_42.rs",
        "relay42Handler panics after a rewind",
        "run cargo test -p rein-vault for the sidebar composer",
        "write a haiku about autumn",
        "the footer picker forgets the provider after a handoff",
    ];
    // The first query counts the scopes once; time the ones after it, as
    // every turn after the first pays.
    let started = std::time::Instant::now();
    inject(&store, prompts[0], None).await;
    let cold = started.elapsed();
    let mut slowest = std::time::Duration::ZERO;
    for prompt in prompts {
        let started = std::time::Instant::now();
        let hits = inject(&store, prompt, None).await;
        slowest = slowest.max(started.elapsed());
        assert!(hits.len() <= RELEVANT_MAX_ITEMS);
    }
    eprintln!("10k notes: first query {cold:?}, slowest warm query {slowest:?}");
    // Generous: debug build, shared CI box. Release is far faster.
    assert!(
        slowest < std::time::Duration::from_millis(1_500),
        "{slowest:?}"
    );
}
