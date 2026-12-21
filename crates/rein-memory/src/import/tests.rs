//! Imports: a rein export, a Markdown file, Claude Code's auto-memory.

use chrono::Utc;
use rein_protocol::{
    HarnessKind, MemoryExport, MemoryKind, MemoryOrigin, MemoryProposal, MemoryScopeKind,
    MemoryStatus,
};

use super::*;
use crate::markdown::Header;
use crate::store::NewMemory;
use crate::{Access, Actor, MemoryStore, ScopeSet};

fn note(
    kind: MemoryScopeKind,
    scope: &str,
    title: &str,
    body: &str,
    memory_kind: MemoryKind,
) -> NewMemory {
    NewMemory {
        kind: Some(memory_kind),
        scope_kind: kind,
        scope_id: scope.into(),
        title: title.into(),
        body: body.into(),
        details: None,
        tags: vec!["shell".into()],
        origin: MemoryOrigin::UserAuthored,
        status: MemoryStatus::Active,
        pinned: false,
        accepted: true,
        local_only: false,
        external_ctx: false,
        origin_model: None,
        proposal: None,
        source_harness: None,
        source_thread_id: None,
        source_turn_id: None,
        expires_at: None,
    }
}

fn token() -> String {
    format!("ghp_{}", "aB3dE5fG7hJ9kL2mN4pQ6r")
}

async fn export_of(store: &MemoryStore) -> MemoryExport {
    let (memories, revisions) = store.export().await.unwrap();
    MemoryExport {
        version: 1,
        exported_at: Utc::now(),
        memories,
        revisions: revisions
            .into_iter()
            .map(
                |(memory_id, revision)| rein_protocol::MemoryExportRevision {
                    memory_id,
                    revision,
                },
            )
            .collect(),
    }
}

#[tokio::test]
async fn an_export_imported_as_mine_into_an_empty_store_reproduces_the_notes() {
    let source = MemoryStore::in_memory().await.unwrap();
    let mut pinned = note(
        MemoryScopeKind::Global,
        "global",
        "Short answers",
        "Command first.",
        MemoryKind::Preference,
    );
    pinned.pinned = true;
    let mut local = note(
        MemoryScopeKind::Project,
        "git:abc",
        "Run make check",
        "It migrates first.",
        MemoryKind::Convention,
    );
    local.local_only = true;
    let mut archived = note(
        MemoryScopeKind::Project,
        "git:abc",
        "Old flag",
        "Gone now.",
        MemoryKind::Fact,
    );
    archived.status = MemoryStatus::Archived;
    for new in [pinned, local, archived] {
        source
            .insert(new, &Actor::User, "written in rein")
            .await
            .unwrap();
    }
    let export = export_of(&source).await;
    // Through JSON, as the zip carries it.
    let export: MemoryExport =
        serde_json::from_str(&serde_json::to_string(&export).unwrap()).unwrap();
    let (items, skipped) = from_export(&export);
    assert_eq!(skipped, 0);

    let target = MemoryStore::in_memory().await.unwrap();
    let report = target
        .import_notes(items.clone(), true, ImportFrom::File, skipped)
        .await
        .unwrap();
    assert_eq!(report.imported, 3);
    let (copied, _) = target.export().await.unwrap();
    let key = |memory: &rein_protocol::Memory| {
        (
            memory.scope.kind,
            memory.scope.id.clone(),
            memory.kind,
            memory.title.clone(),
            memory.body.clone(),
            memory.tags.clone(),
            memory.pinned,
            memory.local_only,
            memory.status,
        )
    };
    let mut want: Vec<_> = export.memories.iter().map(key).collect();
    let mut got: Vec<_> = copied.iter().map(key).collect();
    want.sort_by(|a, b| a.3.cmp(&b.3));
    got.sort_by(|a, b| a.3.cmp(&b.3));
    assert_eq!(got, want);
    assert!(
        copied
            .iter()
            .all(|memory| memory.origin == MemoryOrigin::UserAuthored)
    );

    // Importing the same file again changes nothing.
    let again = target
        .import_notes(items, true, ImportFrom::File, 0)
        .await
        .unwrap();
    assert_eq!((again.imported, again.duplicates), (0, 3));
}

#[tokio::test]
async fn a_markdown_export_keeps_title_body_kind_and_pin() {
    let source = MemoryStore::in_memory().await.unwrap();
    let mut pinned = note(
        MemoryScopeKind::Project,
        "git:abc",
        "Run make check",
        "It migrates first.",
        MemoryKind::Convention,
    );
    pinned.pinned = true;
    source
        .insert(pinned, &Actor::User, "written in rein")
        .await
        .unwrap();
    let access = Access::Scoped(ScopeSet {
        project: Some("git:abc".into()),
        ..ScopeSet::default()
    });
    let (text, _) = source
        .markdown(&Header::project("git:abc", "rein"), &access)
        .await
        .unwrap();
    let items = from_markdown(&text).unwrap();
    assert_eq!(items.len(), 1);
    let target = MemoryStore::in_memory().await.unwrap();
    let report = target
        .import_notes(items, true, ImportFrom::File, 0)
        .await
        .unwrap();
    assert_eq!(report.imported, 1);
    let copied = target.markdown_notes(&access).await.unwrap();
    assert_eq!(copied.len(), 1);
    assert_eq!(copied[0].title, "Run make check");
    assert_eq!(copied[0].body, "It migrates first.");
    assert_eq!(copied[0].kind, Some(MemoryKind::Convention));
    assert!(copied[0].pinned);
    // A Markdown file that names no scope gives nothing.
    assert!(
        from_markdown("## A\n<!-- kind=fact -->\n")
            .unwrap()
            .is_empty()
    );
}

fn claude_file(kind: &str, name: &str, description: &str, body: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: \"{description}\"\nmetadata:\n  node_type: memory\n  type: {kind}\n  originSessionId: abc\n---\n\n{body}\n"
    )
}

#[test]
fn claude_files_map_their_four_types_and_skip_the_index() {
    let cases = [
        ("user", MemoryKind::Preference, true),
        ("feedback", MemoryKind::Convention, false),
        ("project", MemoryKind::Fact, false),
        ("reference", MemoryKind::Fact, false),
    ];
    for (kind, expected, global) in cases {
        let parsed =
            parse_claude(&claude_file(kind, "a-note", "Prefers pnpm", "Never npm.")).unwrap();
        assert_eq!(parsed.kind.kind(), expected, "{kind}");
        assert_eq!(parsed.kind.is_global(), global, "{kind}");
        assert_eq!(parsed.title, "Prefers pnpm");
        assert_eq!(parsed.body, "Never npm.");
    }
    // The older layout: `type` at the top level, no description.
    let parsed =
        parse_claude("---\nname: build_once\ntype: feedback\n---\nBuild at the end.\n").unwrap();
    assert_eq!(parsed.title, "build once");
    assert_eq!(parsed.kind, ClaudeType::Feedback);
    // MEMORY.md is an index without front matter; an unknown type is no note.
    assert!(parse_claude("- [a](a.md) — a note\n").is_none());
    assert!(parse_claude(&claude_file("diary", "x", "y", "z")).is_none());
    // A long description is cut at a word for the title and kept in full.
    let long = "word ".repeat(40);
    let parsed = parse_claude(&claude_file("project", "x", long.trim(), "Body.")).unwrap();
    assert!(parsed.title.chars().count() <= rein_protocol::memory::MEMORY_TITLE_MAX_CHARS);
    assert!(parsed.title.ends_with('…'));
    assert!(parsed.body.starts_with(long.trim()));
    assert!(parsed.body.ends_with("Body."));
}

#[test]
fn claude_folders_are_named_after_the_path_with_every_other_character_a_dash() {
    assert_eq!(
        claude_folder_name("/home/me/Github/rein"),
        "-home-me-Github-rein"
    );
    assert_eq!(
        claude_folder_name("/home/me/.cache/h4rn-tmp"),
        "-home-me--cache-h4rn-tmp"
    );
    assert_eq!(
        claude_folder_name("C:\\Users\\me\\repo"),
        "C--Users-me-repo"
    );
}

#[tokio::test]
async fn claude_notes_import_as_suggestions_and_secrets_are_refused_one_by_one() {
    let store = MemoryStore::in_memory().await.unwrap();
    let item = |kind: ClaudeType, title: &str, body: &str| ImportItem {
        scope_kind: if kind.is_global() {
            MemoryScopeKind::Global
        } else {
            MemoryScopeKind::Project
        },
        scope_id: if kind.is_global() {
            "global".into()
        } else {
            "git:abc".into()
        },
        kind: kind.kind(),
        title: title.into(),
        body: body.into(),
        tags: Vec::new(),
        pinned: false,
        local_only: false,
        state: ItemState::Active,
        source_harness: Some(HarnessKind::ClaudeCode),
    };
    let items = vec![
        item(ClaudeType::User, "Prefers pnpm", "Never npm."),
        item(ClaudeType::Feedback, "Build once", "One build at the end."),
        item(ClaudeType::Project, "Relay on Coolify", "Deploys on push."),
        item(ClaudeType::Reference, "Grafana board", "The latency board."),
        item(
            ClaudeType::Project,
            "Deploy key",
            &format!("Use {}", token()),
        ),
        item(ClaudeType::User, "Prefers pnpm", "Never npm."),
    ];
    let report = store
        .import_notes(items, false, ImportFrom::ClaudeCode, 1)
        .await
        .unwrap();
    assert_eq!(report.imported, 4);
    assert_eq!(report.secrets, 1);
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.skipped, 1, "the caller's count is kept");
    assert!(!report.as_mine);
    for id in &report.ids {
        let memory = store.get(id, &Access::Everything).await.unwrap().unwrap();
        assert_eq!(memory.status, MemoryStatus::Suggested);
        assert_eq!(memory.proposal, Some(MemoryProposal::Create));
        assert!(!memory.accepted);
        assert_eq!(memory.source_harness, Some(HarnessKind::ClaudeCode));
        let history = store.revisions(id).await.unwrap();
        assert_eq!(history[0].reason, REASON_CLAUDE);
    }
    let kinds: Vec<MemoryKind> = {
        let mut kinds = Vec::new();
        for id in &report.ids {
            kinds.push(
                store
                    .get(id, &Access::Everything)
                    .await
                    .unwrap()
                    .unwrap()
                    .kind
                    .unwrap(),
            );
        }
        kinds
    };
    assert_eq!(
        kinds,
        vec![
            MemoryKind::Preference,
            MemoryKind::Convention,
            MemoryKind::Fact,
            MemoryKind::Fact
        ]
    );
}

#[tokio::test]
async fn a_note_the_person_deleted_is_not_imported_again() {
    let store = MemoryStore::in_memory().await.unwrap();
    let memory = store
        .insert(
            note(
                MemoryScopeKind::Global,
                "global",
                "Short answers",
                "Command first.",
                MemoryKind::Preference,
            ),
            &Actor::User,
            "written in rein",
        )
        .await
        .unwrap();
    store.delete(&memory.id, &Actor::User).await.unwrap();
    let item = ImportItem {
        scope_kind: MemoryScopeKind::Global,
        scope_id: "global".into(),
        kind: MemoryKind::Preference,
        title: "Short answers".into(),
        body: "Command first.".into(),
        tags: Vec::new(),
        pinned: false,
        local_only: false,
        state: ItemState::Active,
        source_harness: None,
    };
    let report = store
        .import_notes(vec![item], true, ImportFrom::File, 0)
        .await
        .unwrap();
    assert_eq!((report.imported, report.deleted), (0, 1));
}
