//! The Markdown text form: render, strict parse, plan, and the all-or-nothing
//! apply through the store's write path.

use std::collections::HashMap;
use std::sync::Arc;

use rein_protocol::memory_text::{MemoryMarkdownApply, MemoryMarkdownErrorCode};
use rein_protocol::{Memory, MemoryKind, MemoryOrigin, MemoryScopeKind, MemoryStatus};

use super::*;
use crate::store::NewMemory;
use crate::{Access, Actor, MemoryStore, ScopeSet};

fn global() -> Access {
    Access::Scoped(ScopeSet {
        global: true,
        ..ScopeSet::default()
    })
}

fn project(key: &str) -> Access {
    Access::Scoped(ScopeSet {
        project: Some(key.into()),
        ..ScopeSet::default()
    })
}

fn note(kind: MemoryScopeKind, scope: &str, title: &str, body: &str) -> NewMemory {
    NewMemory {
        kind: Some(if kind == MemoryScopeKind::Global {
            MemoryKind::Preference
        } else {
            MemoryKind::Fact
        }),
        scope_kind: kind,
        scope_id: scope.into(),
        title: title.into(),
        body: body.into(),
        details: None,
        tags: Vec::new(),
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

async fn seed(store: &MemoryStore, notes: Vec<NewMemory>) -> Vec<Memory> {
    let mut out = Vec::new();
    for new in notes {
        out.push(
            store
                .insert(new, &Actor::User, "written in rein")
                .await
                .unwrap(),
        );
    }
    out
}

fn target<'a>(access: &'a Access, kind: MemoryScopeKind, id: &'a str) -> Target<'a> {
    Target {
        access,
        scope_kind: kind,
        scope_id: id,
    }
}

/// A GitHub-shaped token, built at run time so no literal credential sits
/// in the source.
fn token() -> String {
    format!("ghp_{}", "aB3dE5fG7hJ9kL2mN4pQ6r")
}

#[tokio::test]
async fn a_rendered_scope_parses_back_to_no_changes_even_with_awkward_bodies() {
    let store = MemoryStore::in_memory().await.unwrap();
    let mut pinned = note(
        MemoryScopeKind::Project,
        "git:abc",
        "#324: SQLite writes use BEGIN IMMEDIATE",
        "A deferred BEGIN fails with\n\"database is locked\".\n\n## Not a heading\n\\## Escaped already\n### A sub heading\n##",
    );
    pinned.pinned = true;
    let notes = seed(
        &store,
        vec![
            pinned,
            note(MemoryScopeKind::Project, "git:abc", "Run make check", ""),
            note(
                MemoryScopeKind::Project,
                "git:abc",
                "Comments stay <!-- x --> in text",
                "<!-- not meta -->\nline",
            ),
        ],
    )
    .await;
    let access = project("git:abc");
    let (text, count) = store
        .markdown(&Header::project("git:abc", "rein"), &access)
        .await
        .unwrap();
    assert_eq!(count.len(), 3);
    assert_eq!(count[0], notes[0].id);
    assert!(
        text.starts_with("# rein — project memory\n<!-- rein memory · project rein (git:abc) ·")
    );
    assert!(text.contains(&format!(
        "<!-- id={} rev=1 kind=fact pinned -->",
        notes[0].id
    )));
    let parsed = parse(&text).expect("a rendered text parses");
    assert_eq!(
        parsed.scope,
        Some((MemoryScopeKind::Project, "git:abc".into()))
    );
    assert_eq!(parsed.blocks.len(), 3);
    assert_eq!(
        parsed.blocks[0].body, notes[0].body,
        "the body survives as written"
    );
    let current = store.markdown_notes(&access).await.unwrap();
    let set = plan(&parsed, &current, None, &HashMap::new()).unwrap();
    assert!(set.is_empty(), "{set:?}");
    // Global renders its own header and reads back as global.
    let (text, _) = store.markdown(&Header::global(), &global()).await.unwrap();
    assert_eq!(
        parse(&text).unwrap().scope,
        Some((MemoryScopeKind::Global, "global".into()))
    );
}

#[tokio::test]
async fn edits_new_blocks_and_deleted_blocks_become_updates_creates_and_archives() {
    let store = MemoryStore::in_memory().await.unwrap();
    let notes = seed(
        &store,
        vec![
            note(
                MemoryScopeKind::Global,
                "global",
                "Short answers",
                "Command first.",
            ),
            note(MemoryScopeKind::Global, "global", "Use pnpm", "Never npm."),
            note(MemoryScopeKind::Global, "global", "Tabs", "Two spaces."),
        ],
    )
    .await;
    let (text, _) = store.markdown(&Header::global(), &global()).await.unwrap();
    let edited = text
        .replace("Command first.", "Command first, then why.")
        .replace(
            &format!("<!-- id={} rev=1 kind=preference -->", notes[1].id),
            &format!("<!-- id={} rev=1 kind=convention pinned -->", notes[1].id),
        )
        .replace(
            &format!(
                "## Tabs\n<!-- id={} rev=1 kind=preference -->\nTwo spaces.\n",
                notes[2].id
            ),
            "",
        )
        + "\n## Reply in English\n<!-- kind=preference -->\nEven when asked in another language.\n";
    let current = store.markdown_notes(&global()).await.unwrap();
    let set = plan(&parse(&edited).unwrap(), &current, None, &HashMap::new()).unwrap();
    assert_eq!(set.updates.len(), 2);
    let first = &set.updates[0];
    assert_eq!(first.id, notes[0].id);
    assert_eq!(
        first.revision, 1,
        "an update carries the revision it was read at"
    );
    assert_eq!(first.body.as_deref(), Some("Command first, then why."));
    assert_eq!(first.title, None);
    let second = &set.updates[1];
    assert_eq!(second.kind, Some(MemoryKind::Convention));
    assert_eq!(second.pinned, Some(true));
    assert_eq!(set.creates.len(), 1);
    assert_eq!(set.creates[0].title, "Reply in English");
    assert_eq!(set.archives.len(), 1);
    assert_eq!(set.archives[0].id, notes[2].id);

    // Deleting a block asks first; nothing changes until the count is echoed.
    let access = global();
    let first_try = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &edited,
            ApplyAs::default(),
            &Actor::User,
        )
        .await
        .unwrap();
    let MemoryMarkdownApply::Confirm {
        archive,
        titles,
        token,
    } = first_try
    else {
        panic!("not a question: {first_try:?}");
    };
    assert_eq!((archive, titles), (1, vec!["Tabs".to_owned()]));
    assert_eq!(store.markdown_notes(&access).await.unwrap().len(), 3);
    // The count alone is not a confirmation: the token names the plan.
    let count_only = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &edited,
            ApplyAs {
                confirm_archive: Some(1),
                ..ApplyAs::default()
            },
            &Actor::User,
        )
        .await
        .unwrap();
    assert!(
        matches!(count_only, MemoryMarkdownApply::Confirm { .. }),
        "{count_only:?}"
    );
    let applied = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &edited,
            ApplyAs {
                confirm_archive: Some(1),
                confirm_token: Some(&token),
                ..ApplyAs::default()
            },
            &Actor::User,
        )
        .await
        .unwrap();
    let MemoryMarkdownApply::Applied {
        updated,
        created,
        archived,
        duplicates,
        ..
    } = applied
    else {
        panic!("not applied: {applied:?}");
    };
    assert_eq!((updated, created, archived, duplicates), (2, 1, 1, 0));
    let tabs = store
        .get(&notes[2].id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tabs.status, MemoryStatus::Archived);
    let pnpm = store
        .get(&notes[1].id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert!(pnpm.pinned);
    assert_eq!(pnpm.kind, Some(MemoryKind::Convention));
    assert_eq!(pnpm.revision, 2);
    let history = store.revisions(&notes[0].id).await.unwrap();
    assert_eq!(history[0].reason, REASON_EDITED);
    let new = store
        .markdown_notes(&access)
        .await
        .unwrap()
        .into_iter()
        .find(|memory| memory.title == "Reply in English")
        .expect("the new note");
    assert_eq!(new.origin, MemoryOrigin::UserAuthored);
    assert!(new.accepted);
}

#[test]
fn the_parser_is_strict_and_names_each_line() {
    let text = "# rein — memory about you\nstray words\n\n## One\nno meta here\n\n## Two\n<!-- kind=opinion -->\n\n## Three\n<!-- id=mem_1 kind=fact -->\n\n## Four\n<!-- kind=fact colour=blue -->\n\n## Five\n<!-- kind=fact\n\n## Six\n<!-- id=mem_6 rev=2 kind=fact -->\n\n## Seven\n<!-- id=mem_6 rev=2 kind=fact -->\n";
    let errors = parse(text).unwrap_err();
    let found: Vec<(u32, MemoryMarkdownErrorCode)> = errors
        .iter()
        .map(|error| (error.line, error.code))
        .collect();
    assert_eq!(
        found,
        vec![
            (2, MemoryMarkdownErrorCode::TextBeforeFirstNote),
            (4, MemoryMarkdownErrorCode::MissingMeta),
            (8, MemoryMarkdownErrorCode::BadKind),
            (11, MemoryMarkdownErrorCode::BadRevision),
            (14, MemoryMarkdownErrorCode::BadMeta),
            (17, MemoryMarkdownErrorCode::UnclosedComment),
            (23, MemoryMarkdownErrorCode::DuplicateId),
        ]
    );
    let bad = errors
        .iter()
        .find(|error| error.code == MemoryMarkdownErrorCode::BadMeta)
        .unwrap();
    assert_eq!(bad.detail.as_deref(), Some("colour=blue"));
    // Empty title, too long, credential: by the heading's line.
    let long = "x".repeat(MEMORY_TITLE_MAX_CHARS + 1);
    let text = format!(
        "## \n<!-- kind=fact -->\n\n## {long}\n<!-- kind=fact -->\n\n## Deploy\n<!-- kind=fact -->\ntoken {}\n",
        token()
    );
    let parsed = parse(&text).unwrap();
    let errors = plan(&parsed, &[], None, &HashMap::new()).unwrap_err();
    let found: Vec<(u32, MemoryMarkdownErrorCode)> = errors
        .iter()
        .map(|error| (error.line, error.code))
        .collect();
    assert_eq!(
        found,
        vec![
            (1, MemoryMarkdownErrorCode::EmptyTitle),
            (4, MemoryMarkdownErrorCode::TitleTooLong),
            (7, MemoryMarkdownErrorCode::Secret),
        ]
    );
    for error in &errors {
        assert!(
            !error.message.contains(&token()),
            "an error echoed the secret"
        );
    }
}

/// Ten notes; one problem anywhere applies nothing at all.
#[tokio::test]
async fn one_stale_revision_secret_or_parse_error_among_ten_applies_nothing() {
    let store = MemoryStore::in_memory().await.unwrap();
    let notes = seed(
        &store,
        (0..10)
            .map(|n| {
                note(
                    MemoryScopeKind::Project,
                    "git:abc",
                    &format!("Note {n}"),
                    &format!("Body {n}"),
                )
            })
            .collect(),
    )
    .await;
    let access = project("git:abc");
    let (text, _) = store
        .markdown(&Header::project("git:abc", "rein"), &access)
        .await
        .unwrap();
    // Every body changes, so all ten would update.
    let all_edited = (0..10).fold(text.clone(), |text, n| {
        text.replace(&format!("Body {n}\n"), &format!("Body {n}, edited\n"))
    });
    let unchanged = |store: &MemoryStore| {
        let store = store.clone();
        let access = access.clone();
        async move {
            for memory in store.markdown_notes(&access).await.unwrap() {
                assert_eq!(memory.revision, 1, "{} changed", memory.title);
                assert!(!memory.body.contains("edited"));
            }
        }
    };

    // A stale revision: note 7 changed after the text was read.
    store
        .update(
            &notes[7].id,
            crate::store::Change {
                title: Some("Note 7 renamed".into()),
                ..crate::store::Change::default()
            },
            &Actor::User,
            "edited in rein",
            Some(1),
        )
        .await
        .unwrap();
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Project, "git:abc"),
            &all_edited,
            ApplyAs::default(),
            &Actor::User,
        )
        .await
        .unwrap();
    let MemoryMarkdownApply::Rejected { errors } = answer else {
        panic!("applied despite a stale note: {answer:?}");
    };
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].code, MemoryMarkdownErrorCode::Stale);
    assert_eq!(errors[0].detail.as_deref(), Some("2"));
    let line = all_edited
        .lines()
        .position(|line| line.contains(&format!("id={}", notes[7].id)))
        .unwrap();
    assert_eq!(
        errors[0].line as usize,
        line + 1,
        "the stale note's comment line"
    );
    for memory in store.markdown_notes(&access).await.unwrap() {
        assert!(
            !memory.body.contains("edited"),
            "{} was written",
            memory.title
        );
    }

    // A fresh text with a credential in note 4.
    let store = MemoryStore::in_memory().await.unwrap();
    seed(
        &store,
        (0..10)
            .map(|n| {
                note(
                    MemoryScopeKind::Project,
                    "git:abc",
                    &format!("Note {n}"),
                    &format!("Body {n}"),
                )
            })
            .collect(),
    )
    .await;
    let (text, _) = store
        .markdown(&Header::project("git:abc", "rein"), &access)
        .await
        .unwrap();
    let all_edited = (0..10).fold(text.clone(), |text, n| {
        text.replace(&format!("Body {n}\n"), &format!("Body {n}, edited\n"))
    });
    let with_secret = all_edited.replace("Body 4, edited", &format!("Body 4 uses {}", token()));
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Project, "git:abc"),
            &with_secret,
            ApplyAs::default(),
            &Actor::User,
        )
        .await
        .unwrap();
    assert!(
        matches!(&answer, MemoryMarkdownApply::Rejected { errors } if errors.len() == 1 && errors[0].code == MemoryMarkdownErrorCode::Secret),
        "{answer:?}"
    );
    unchanged(&store).await;

    // A parse error after note 9.
    let broken = format!("{all_edited}\n## Eleven\n");
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Project, "git:abc"),
            &broken,
            ApplyAs::default(),
            &Actor::User,
        )
        .await
        .unwrap();
    let MemoryMarkdownApply::Rejected { errors } = answer else {
        panic!("applied despite a parse error");
    };
    assert_eq!(errors[0].code, MemoryMarkdownErrorCode::MissingMeta);
    assert_eq!(errors[0].line as usize, broken.lines().count());
    unchanged(&store).await;

    // The same text, clean, applies all ten.
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Project, "git:abc"),
            &all_edited,
            ApplyAs::default(),
            &Actor::User,
        )
        .await
        .unwrap();
    assert!(
        matches!(answer, MemoryMarkdownApply::Applied { updated: 10, .. }),
        "{answer:?}"
    );
}

/// Live secret values: anything containing the value is refused.
struct Held(String);

impl rein_core::secrets::LiveSecrets for Held {
    fn contains_live_secret(&self, text: &str) -> bool {
        text.contains(&self.0)
    }
}

#[tokio::test]
async fn live_values_are_refused_by_line_and_duplicates_are_not_saved_twice() {
    let store = MemoryStore::in_memory().await.unwrap();
    seed(
        &store,
        vec![note(
            MemoryScopeKind::Global,
            "global",
            "Use pnpm",
            "Never npm.",
        )],
    )
    .await;
    let value = format!("{}-{}", "card", "value-held-now");
    store.set_live_secrets(Arc::new(Held(value.clone())));
    let access = global();
    let (text, _) = store.markdown(&Header::global(), &access).await.unwrap();
    let with_live = format!("{text}\n## Staging\n<!-- kind=fact -->\nStaging uses {value}.\n");
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &with_live,
            ApplyAs::default(),
            &Actor::User,
        )
        .await
        .unwrap();
    let MemoryMarkdownApply::Rejected { errors } = answer else {
        panic!("a live value was saved");
    };
    assert_eq!(errors[0].code, MemoryMarkdownErrorCode::Secret);
    assert_eq!(errors[0].detail.as_deref(), Some("live_value"));
    assert_eq!(
        errors[0].line as usize,
        with_live
            .lines()
            .position(|line| line == "## Staging")
            .unwrap()
            + 1
    );

    // A new block that says what a note already says is skipped and counted.
    let again = format!("{text}\n## Use pnpm\n<!-- kind=preference -->\nNever npm.\n");
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &again,
            ApplyAs::default(),
            &Actor::User,
        )
        .await
        .unwrap();
    assert!(
        matches!(
            answer,
            MemoryMarkdownApply::Applied {
                created: 0,
                duplicates: 1,
                ..
            }
        ),
        "{answer:?}"
    );
    assert_eq!(store.markdown_notes(&access).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_block_retyped_without_its_id_is_the_same_note_and_a_text_applied_twice_changes_nothing()
{
    let store = MemoryStore::in_memory().await.unwrap();
    let notes = seed(
        &store,
        vec![note(
            MemoryScopeKind::Global,
            "global",
            "Use pnpm",
            "Never npm.",
        )],
    )
    .await;
    let access = global();
    // The block lost its id but says the same: the same note, pinned now.
    let text = "## Use pnpm\n<!-- kind=preference pinned -->\nNever npm.\n";
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            text,
            ApplyAs::default(),
            &Actor::User,
        )
        .await
        .unwrap();
    assert!(
        matches!(
            answer,
            MemoryMarkdownApply::Applied {
                updated: 1,
                created: 0,
                archived: 0,
                duplicates: 0,
                ..
            }
        ),
        "{answer:?}"
    );
    let kept = store
        .get(&notes[0].id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.status, MemoryStatus::Active);
    assert!(kept.pinned);

    // A text with a new block, applied twice: the second time it is the
    // note the first one made, not a new one and not an archive.
    let (read, ids) = store.markdown(&Header::global(), &access).await.unwrap();
    let edited = format!("{read}\n## Reply in English\n<!-- kind=preference -->\n");
    for round in 0..2 {
        let answer = store
            .apply_markdown(
                target(&access, MemoryScopeKind::Global, "global"),
                &edited,
                ApplyAs {
                    read_ids: Some(&ids),
                    ..ApplyAs::default()
                },
                &Actor::User,
            )
            .await
            .unwrap();
        let created = u32::from(round == 0);
        assert!(
            matches!(answer, MemoryMarkdownApply::Applied { created: c, archived: 0, .. } if c == created),
            "round {round}: {answer:?}"
        );
    }
    assert_eq!(store.markdown_notes(&access).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_note_saved_after_the_text_was_read_is_never_archived_by_it() {
    let store = MemoryStore::in_memory().await.unwrap();
    seed(
        &store,
        vec![note(
            MemoryScopeKind::Global,
            "global",
            "Use pnpm",
            "Never npm.",
        )],
    )
    .await;
    let access = global();
    let (read, ids) = store.markdown(&Header::global(), &access).await.unwrap();
    // Saved by someone else while the text was open.
    let later = seed(
        &store,
        vec![note(
            MemoryScopeKind::Global,
            "global",
            "Tabs",
            "Two spaces.",
        )],
    )
    .await;
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &read,
            ApplyAs {
                read_ids: Some(&ids),
                ..ApplyAs::default()
            },
            &Actor::User,
        )
        .await
        .unwrap();
    assert!(
        matches!(answer, MemoryMarkdownApply::Applied { archived: 0, .. }),
        "{answer:?}"
    );
    let later = store
        .get(&later[0].id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(later.status, MemoryStatus::Active);
    // Without the ids the text was read with, it would be archived (asked first).
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &read,
            ApplyAs::default(),
            &Actor::User,
        )
        .await
        .unwrap();
    assert!(
        matches!(answer, MemoryMarkdownApply::Confirm { archive: 1, .. }),
        "{answer:?}"
    );
}

/// `text` without the block titled `title`.
fn without_block(text: &str, title: &str) -> String {
    let start = text
        .find(&format!("## {title}\n"))
        .unwrap_or_else(|| panic!("no block {title} in {text}"));
    let end = text[start + 3..]
        .find("\n## ")
        .map_or(text.len(), |offset| start + 3 + offset + 1);
    format!("{}{}", &text[..start], &text[end..])
}

/// A note edited on another device while the archive question is open is
/// not archived: the confirmation is for the revision the text was read
/// at, and the apply stops (B12).
#[tokio::test]
async fn a_note_edited_while_its_archive_is_confirmed_is_not_archived() {
    let store = MemoryStore::in_memory().await.unwrap();
    let notes = seed(
        &store,
        vec![
            note(MemoryScopeKind::Global, "global", "Use pnpm", "Never npm."),
            note(MemoryScopeKind::Global, "global", "Tabs", "Two spaces."),
        ],
    )
    .await;
    let access = global();
    let (read, pairs) = store
        .markdown_read(&Header::global(), &access)
        .await
        .unwrap();
    let (ids, revisions): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
    let edited = without_block(&read, "Tabs");
    let base = ApplyAs {
        read_ids: Some(&ids),
        read_revisions: Some(&revisions),
        ..ApplyAs::default()
    };
    let asked = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &edited,
            base,
            &Actor::User,
        )
        .await
        .unwrap();
    let MemoryMarkdownApply::Confirm { token, .. } = asked else {
        panic!("not a question: {asked:?}");
    };
    // Another device edits the note while the question is open.
    store
        .update(
            &notes[1].id,
            crate::store::Change {
                body: Some("Four spaces.".into()),
                ..crate::store::Change::default()
            },
            &Actor::User,
            "edited elsewhere",
            None,
        )
        .await
        .unwrap();
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &edited,
            ApplyAs {
                confirm_archive: Some(1),
                confirm_token: Some(&token),
                ..base
            },
            &Actor::User,
        )
        .await
        .unwrap();
    assert!(
        matches!(answer, MemoryMarkdownApply::Rejected { .. }),
        "{answer:?}"
    );
    let tabs = store
        .get(&notes[1].id, &Access::Everything)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tabs.status, MemoryStatus::Active);
    assert_eq!(tabs.body, "Four spaces.");
}

/// A confirmation names one plan: a different deletion of the same count
/// (the external file changed under the question) asks again (B12).
#[tokio::test]
async fn a_confirmation_never_applies_a_different_plan_of_the_same_count() {
    let store = MemoryStore::in_memory().await.unwrap();
    let notes = seed(
        &store,
        vec![
            note(MemoryScopeKind::Global, "global", "Use pnpm", "Never npm."),
            note(MemoryScopeKind::Global, "global", "Tabs", "Two spaces."),
        ],
    )
    .await;
    let access = global();
    let (read, pairs) = store
        .markdown_read(&Header::global(), &access)
        .await
        .unwrap();
    let (ids, revisions): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
    let base = ApplyAs {
        read_ids: Some(&ids),
        read_revisions: Some(&revisions),
        ..ApplyAs::default()
    };
    let asked = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &without_block(&read, "Tabs"),
            base,
            &Actor::User,
        )
        .await
        .unwrap();
    let MemoryMarkdownApply::Confirm { token, .. } = asked else {
        panic!("not a question: {asked:?}");
    };
    let answer = store
        .apply_markdown(
            target(&access, MemoryScopeKind::Global, "global"),
            &without_block(&read, "Use pnpm"),
            ApplyAs {
                confirm_archive: Some(1),
                confirm_token: Some(&token),
                ..base
            },
            &Actor::User,
        )
        .await
        .unwrap();
    assert!(
        matches!(&answer, MemoryMarkdownApply::Confirm { titles, .. } if titles == &["Use pnpm".to_owned()]),
        "{answer:?}"
    );
    for note in &notes {
        let now = store
            .get(&note.id, &Access::Everything)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(now.status, MemoryStatus::Active, "{}", now.title);
    }
}
