//! Frames written by a client or daemon without this feature's new fields
//! still parse, so an older app and a newer daemon (or the reverse) keep
//! working.

use rein_protocol::{
    ClientFrame, ClientRequest, GitPushResult, GitThreadStatus, MissingWorktree,
    SourceControlModelMode, SourceControlModelSetting, TextGenerationSettings,
    TextGenerationSettingsUpdate, TitleModelMode, TitleModelSetting, WorktreeRestore,
};

fn request(json: &str) -> ClientRequest {
    serde_json::from_str::<ClientFrame>(json)
        .expect("an older frame parses")
        .body
}

#[test]
fn git_commit_without_optional_fields_keeps_its_defaults() {
    let body =
        request(r#"{"id":1,"body":{"type":"git_commit","thread_id":"th_1","message":"Fix it"}}"#);
    match body {
        ClientRequest::GitCommit {
            thread_id,
            message,
            include_unstaged,
            paths,
            whole,
            expect,
        } => {
            assert_eq!(thread_id.as_str(), "th_1");
            assert_eq!(message, "Fix it");
            assert!(!include_unstaged);
            assert_eq!(paths, None);
            assert_eq!(whole, None);
            assert_eq!(expect, None, "an older client pins nothing");
        }
        other => panic!("unexpected request: {other:?}"),
    }
}

#[test]
fn git_push_defaults_to_not_creating_an_upstream() {
    let body = request(r#"{"id":1,"body":{"type":"git_push","thread_id":"th_1"}}"#);
    match body {
        ClientRequest::GitPush {
            set_upstream,
            long_push: false,
            ..
        } => assert!(!set_upstream),
        other => panic!("unexpected request: {other:?}"),
    }
}

#[test]
fn an_older_forge_open_pr_is_not_a_draft() {
    let body = request(
        r#"{"id":1,"body":{"type":"forge_open_pr","thread_id":"th_1","repo":null,"title":"T","body":"B","base":"main"}}"#,
    );
    match body {
        ClientRequest::ForgeOpenPr {
            draft,
            long_push: false,
            ..
        } => assert!(!draft),
        other => panic!("unexpected request: {other:?}"),
    }
}

#[test]
fn an_older_handoff_names_no_single_review_thread() {
    let body = request(
        r#"{"id":1,"body":{"type":"forge_hand_pr_to_agent","account_id":null,"repo":{"forge":"github","base_url":"https://github.com","owner":"acme","repo":"widget"},"number":7,"thread_id":"th_1","target":null}}"#,
    );
    match body {
        ClientRequest::ForgeHandPrToAgent {
            review_thread_id, ..
        } => assert_eq!(review_thread_id, None),
        other => panic!("unexpected request: {other:?}"),
    }
}

#[test]
fn an_older_client_saving_a_title_model_keeps_the_commit_and_pr_mode() {
    // A client built before the Commit & PR mode never sends source_control.
    let body = request(
        r#"{"id":1,"body":{"type":"set_text_generation_settings","settings":{"title":{"mode":"off","harness":null,"generator_id":null,"model":null}}}}"#,
    );
    let ClientRequest::SetTextGenerationSettings { settings } = body else {
        panic!("unexpected request: {body:?}");
    };
    let current = TextGenerationSettings {
        title: TitleModelSetting::default(),
        source_control: SourceControlModelSetting {
            mode: SourceControlModelMode::CodingAgent,
            harness: None,
            generator_id: None,
            model: None,
            instructions: Some("Use the imperative mood.".into()),
        },
    };
    let merged = settings.merged_with(&current);
    assert_eq!(merged.title.mode, TitleModelMode::Off);
    assert_eq!(
        merged.source_control.mode,
        SourceControlModelMode::CodingAgent
    );
    assert_eq!(
        merged.source_control.instructions.as_deref(),
        Some("Use the imperative mood.")
    );
}

#[test]
fn a_client_that_names_the_commit_and_pr_mode_still_turns_it_off() {
    let body = request(
        r#"{"id":1,"body":{"type":"set_text_generation_settings","settings":{"title":{"mode":"coding_agent","harness":null,"generator_id":null,"model":null},"source_control":{"mode":"off","harness":null,"generator_id":null,"model":null,"instructions":null}}}}"#,
    );
    let ClientRequest::SetTextGenerationSettings { settings } = body else {
        panic!("unexpected request: {body:?}");
    };
    let update: TextGenerationSettingsUpdate = settings;
    assert!(update.source_control.is_some());
    let current = TextGenerationSettings {
        title: TitleModelSetting::default(),
        source_control: SourceControlModelSetting {
            mode: SourceControlModelMode::TextGenerator,
            ..SourceControlModelSetting::default()
        },
    };
    assert_eq!(
        update.merged_with(&current).source_control.mode,
        SourceControlModelMode::Off
    );
}

/// A settings file from before the Commit & PR mode follows the thread's
/// coding agent, the same default titles use, so the git button commits in
/// one click out of the box (ADR-077).
#[test]
fn an_older_text_generation_settings_file_follows_the_threads_agent() {
    let settings: TextGenerationSettings = serde_json::from_str(
        r#"{"title":{"mode":"coding_agent","harness":null,"generator_id":null,"model":null}}"#,
    )
    .expect("older settings parse");
    assert_eq!(settings.title.mode, TitleModelMode::CodingAgent);
    assert_eq!(
        settings.source_control.mode,
        SourceControlModelMode::CodingAgent
    );
    assert_eq!(
        settings.source_control.harness, None,
        "the thread's own agent"
    );
    assert_eq!(settings.source_control.instructions, None);
}

/// Off is still a choice: a file that saved it keeps it.
#[test]
fn a_saved_off_stays_off() {
    let settings: TextGenerationSettings = serde_json::from_str(
        r#"{"title":{"mode":"coding_agent","harness":null,"generator_id":null,"model":null},"source_control":{"mode":"off","harness":null,"generator_id":null,"model":null,"instructions":null}}"#,
    )
    .expect("settings parse");
    assert_eq!(settings.source_control.mode, SourceControlModelMode::Off);
}

/// A request from a client built before the one-click git button carries no
/// pinned target and asks for no fallback; both read as absent.
#[test]
fn an_older_git_request_has_no_pinned_target_or_fallback() {
    match request(r#"{"id":1,"body":{"type":"git_push","thread_id":"th_1","set_upstream":true}}"#) {
        ClientRequest::GitPush { expect, .. } => assert_eq!(expect, None),
        other => panic!("unexpected request: {other:?}"),
    }
    match request(
        r#"{"id":1,"body":{"type":"generate_git_commit_message","thread_id":"th_1","include_unstaged":true}}"#,
    ) {
        ClientRequest::GenerateGitCommitMessage {
            fallback,
            expect,
            whole,
            ..
        } => {
            assert!(!fallback);
            assert_eq!(whole, None);
            assert_eq!(expect, None);
        }
        other => panic!("unexpected request: {other:?}"),
    }
    match request(r#"{"id":1,"body":{"type":"generate_pull_request_text","thread_id":"th_1"}}"#) {
        ClientRequest::GeneratePullRequestText { expect, .. } => assert_eq!(expect, None),
        other => panic!("unexpected request: {other:?}"),
    }
}

#[test]
fn only_a_cut_list_has_a_digest_and_older_lists_still_parse() {
    use rein_protocol::{GitChangeSet, MAX_GIT_PATHS};

    let older = serde_json::json!({ "count": 101, "paths": ["a"], "truncated": true });
    let list: GitChangeSet = serde_json::from_value(older).expect("an older list parses");
    assert!(list.digest.is_none());

    let paths = (0..MAX_GIT_PATHS).map(|i| format!("file-{i}"));
    let full = serde_json::to_value(GitChangeSet::new(paths.clone())).expect("a full list");
    assert!(full.get("digest").is_none());
    let cut = GitChangeSet::new(paths.chain(["last".to_owned()]));
    let reply = serde_json::to_value(&cut).expect("a cut list");
    assert!(reply["digest"].is_string());
    assert_eq!(
        serde_json::from_value::<GitChangeSet>(reply).expect("round trip"),
        cut
    );
}

#[test]
fn a_split_remote_can_be_reported_separately_from_unknown_counts() {
    let older = serde_json::json!({
        "remote": "origin",
        "url": "https://github.com/alice/fork.git",
        "branch": "feature",
        "remote_branch_exists": true,
        "ahead": 0,
        "behind": 0,
        "default_branch": "main",
        "ahead_of_default": 1,
    });
    let mut target: rein_protocol::GitPushTarget =
        serde_json::from_value(older).expect("an older push target parses");
    assert!(!target.fetches_elsewhere);
    let reply = serde_json::to_value(&target).expect("a push target serializes");
    assert!(reply.get("fetches_elsewhere").is_none());
    target.fetches_elsewhere = true;
    let reply = serde_json::to_value(&target).expect("a push target serializes");
    assert_eq!(reply["fetches_elsewhere"], true);
    assert!(reply.get("counts_unknown").is_none());
}

/// Protocol 1 named the pushed branch's target `upstream`. A reply written by
/// an older daemon still parses in the new code.
#[test]
fn an_older_push_reply_parses_in_the_new_code() {
    let reply = serde_json::json!({
        "branch": "feature/widget",
        "upstream": "origin/feature/widget",
        "status": GitThreadStatus::default(),
    });
    let result: GitPushResult = serde_json::from_value(reply).expect("an older reply parses");
    assert_eq!(result.branch, "feature/widget");
    assert_eq!(result.remote_branch, "origin/feature/widget");
}

/// The new reply keeps the protocol 1 key, so an older client reads it instead
/// of showing an undefined target.
#[test]
fn a_new_push_reply_keeps_the_key_an_older_client_reads() {
    let result = GitPushResult {
        status_unavailable: false,
        branch: "feature/widget".into(),
        remote_branch: "origin/feature/widget".into(),
        status: GitThreadStatus::default(),
    };
    let reply = serde_json::to_value(&result).expect("serialize");
    assert_eq!(reply["upstream"], "origin/feature/widget");
    assert!(
        reply.get("remote_branch").is_none(),
        "exactly one key travels: {reply}"
    );

    #[derive(serde::Deserialize)]
    struct OlderReply {
        branch: String,
        upstream: String,
    }
    let older: OlderReply = serde_json::from_value(reply).expect("an older client parses");
    assert_eq!(older.branch, "feature/widget");
    assert_eq!(older.upstream, "origin/feature/widget");
}

/// A status from a daemon without pull, new branches and file choice reads as
/// offering none of them, and a newer daemon always says which renames are
/// staged, so a client can tell "none" from "an older daemon".
#[test]
fn a_status_says_whether_the_daemon_can_pull_and_branch() {
    let mut older = serde_json::to_value(GitThreadStatus::default()).expect("serialize");
    assert_eq!(older["staged_renames"], serde_json::json!([]));
    assert!(older.get("can_pull").is_none(), "{older}");
    assert!(older.get("suggested_branch").is_none(), "{older}");
    assert!(older.get("missing_worktree").is_none(), "{older}");
    assert!(older.get("setup_held").is_none(), "{older}");
    older
        .as_object_mut()
        .expect("an object")
        .remove("staged_renames");
    let status: GitThreadStatus = serde_json::from_value(older).expect("an older status parses");
    assert_eq!(status, GitThreadStatus::default());
}

#[test]
fn a_pull_and_a_new_branch_need_no_pinned_target() {
    match request(r#"{"id":1,"body":{"type":"git_pull","thread_id":"th_1"}}"#) {
        ClientRequest::GitPull { expect, .. } => assert_eq!(expect, None),
        other => panic!("unexpected request: {other:?}"),
    }
    match request(
        r#"{"id":1,"body":{"type":"git_create_branch","thread_id":"th_1","name":"rein/x"}}"#,
    ) {
        ClientRequest::GitCreateBranch { name, expect, .. } => {
            assert_eq!(name, "rein/x");
            assert_eq!(expect, None);
        }
        other => panic!("unexpected request: {other:?}"),
    }
}

/// Restoring a worktree names no commit unless its branch is made again, and
/// each state of a missing worktree reads back as it was sent.
#[test]
fn a_missing_worktree_says_how_it_can_come_back() {
    match request(r#"{"id":1,"body":{"type":"restore_worktree","thread_id":"th_1"}}"#) {
        ClientRequest::RestoreWorktree {
            commit,
            use_as_it_is,
            ..
        } => assert_eq!((commit, use_as_it_is), (None, None)),
        other => panic!("unexpected request: {other:?}"),
    }
    let set_up = request(r#"{"id":1,"body":{"type":"set_up_worktree","thread_id":"th_1"}}"#);
    assert!(matches!(set_up, ClientRequest::SetUpWorktree { .. }));
    // It runs commands, as a project action does.
    assert_eq!(
        set_up.required_scope(),
        rein_protocol::connect::PairScope::Terminal
    );
    for (restore, wire) in [
        (WorktreeRestore::Ready, r#"{"state":"ready"}"#),
        (
            WorktreeRestore::BranchGone {
                commit: Some("abc".into()),
            },
            r#"{"state":"branch_gone","commit":"abc"}"#,
        ),
        (
            WorktreeRestore::BranchInUse { path: "/p".into() },
            r#"{"state":"branch_in_use","path":"/p"}"#,
        ),
    ] {
        assert_eq!(serde_json::to_string(&restore).expect("serialize"), wire);
        let read: WorktreeRestore = serde_json::from_str(wire).expect("parse");
        assert_eq!(read, restore);
    }
    // An older daemon says nothing of a checkout that was cut short.
    let wire = r#"{"path":"/p","branch":null,"restore":{"state":"ready"}}"#;
    let read: MissingWorktree = serde_json::from_str(wire).expect("parse");
    assert_eq!(read.interrupted, None);
    assert_eq!(serde_json::to_string(&read).expect("serialize"), wire);
}
