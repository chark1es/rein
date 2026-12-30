//! What a caller chooses about a child beyond its task: its title and role,
//! the most it may do, plan mode, and a request id that makes a resent spawn
//! safe.
//!
//! The permission choices only ever take away. A child starts from the mode
//! its parent's turn has (its own mode held to that turn's grant), and a
//! caller may ask for less of it, never more: a wider mode is refused, not
//! quietly narrowed, so the caller knows what it got. The choice is kept on
//! the record and applied to every later run, so a follow-up cannot give a
//! child back what its launch took away.

use std::sync::Arc;

use rein_protocol::{
    RuntimeMode, SpawnSubagentRequest, SubagentId, SubagentLaunch, SubagentView, ThreadId,
};

use super::{Inner, SubagentError, SubagentManager};

/// The longest title or role, in characters. A thread title's own limit.
const MAX_LABEL_CHARS: usize = 200;

/// How a mode reads in a tool argument and in a refusal.
pub(super) fn mode_name(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::ApprovalRequired => "approval_required",
        RuntimeMode::AutoAcceptEdits => "auto_accept_edits",
        RuntimeMode::Plan => "plan",
        RuntimeMode::FullAccess => "full_access",
    }
}

/// How much a mode lets a child do. Plan is below approval-required here,
/// unlike in [`RuntimeMode::clamped_to`]: a planning parent changes nothing
/// at all, so a child that may ask to is already more than it.
fn reach(mode: RuntimeMode) -> u8 {
    match mode {
        RuntimeMode::Plan => 0,
        RuntimeMode::ApprovalRequired => 1,
        RuntimeMode::AutoAcceptEdits => 2,
        RuntimeMode::FullAccess => 3,
    }
}

/// The caller's choices with blanks dropped, or why they cannot be taken.
/// Also run on what another computer sent.
pub(super) fn checked(launch: SubagentLaunch) -> Result<SubagentLaunch, SubagentError> {
    let request_id = text(launch.request_id);
    if let Some(id) = &request_id
        && !crate::thread_starts::valid_start_id(id)
    {
        return Err(SubagentError::Invalid(format!(
            "request_id must be 1 to {} printable characters without spaces, such as a UUID",
            crate::thread_starts::START_ID_MAX_LEN
        )));
    }
    if launch.mode == Some(RuntimeMode::Plan) {
        return Err(SubagentError::Invalid(
            "plan is not a permission mode here; pass plan: true instead".into(),
        ));
    }
    Ok(SubagentLaunch {
        title: label("title", launch.title)?,
        role: label("role", launch.role)?,
        mode: launch.mode,
        plan: launch.plan,
        agent_id: text(launch.agent_id),
        request_id,
    })
}

fn text(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn label(what: &str, value: Option<String>) -> Result<Option<String>, SubagentError> {
    let Some(value) = text(value) else {
        return Ok(None);
    };
    if value.chars().any(char::is_control) {
        return Err(SubagentError::Invalid(format!(
            "a subagent's {what} must be one line of plain text"
        )));
    }
    if value.chars().count() > MAX_LABEL_CHARS {
        return Err(SubagentError::Invalid(format!(
            "a subagent's {what} is at most {MAX_LABEL_CHARS} characters"
        )));
    }
    Ok(Some(value))
}

/// The mode a new child runs in, from what its parent's turn may do.
pub(super) fn spawn_mode(
    inherited: RuntimeMode,
    launch: &SubagentLaunch,
) -> Result<RuntimeMode, SubagentError> {
    if let Some(asked) = launch.mode
        && reach(asked) > reach(inherited)
    {
        return Err(SubagentError::Invalid(format!(
            "a subagent cannot do more than the turn that starts it: this one runs in {}, so {} \
             is refused; {}",
            mode_name(inherited),
            mode_name(asked),
            if inherited == RuntimeMode::Plan {
                "omit mode, and the child plans too"
            } else {
                "omit mode or choose a stricter one"
            }
        )));
    }
    Ok(later_mode(inherited, launch))
}

/// The mode a later run takes: the parent's now, still held to what the
/// child was launched with. The parent may have been narrowed since, so this
/// never refuses.
pub(super) fn later_mode(inherited: RuntimeMode, launch: &SubagentLaunch) -> RuntimeMode {
    if launch.plan {
        return RuntimeMode::Plan;
    }
    match launch.mode {
        Some(limit) if reach(limit) < reach(inherited) => limit,
        _ => inherited,
    }
}

/// The child's first prompt with its role. It comes last, so a child with no
/// title is still named after its task.
pub(super) fn with_role(prompt: String, launch: &SubagentLaunch) -> String {
    match &launch.role {
        Some(role) => format!("{prompt}\n\n## Your role\n\n{role}"),
        None => prompt,
    }
}

/// How a subagent is named in a tool's text: its title, else its task, on
/// one line.
pub(super) fn display_name(view: &SubagentView) -> String {
    match &view.launch.title {
        Some(title) => title.clone(),
        None => view.task.replace('\n', " "),
    }
}

/// What a request asks for, without its request id. A resent request must
/// ask for the same thing.
pub(super) fn fingerprint(request: &SpawnSubagentRequest) -> String {
    use sha2::Digest;
    let mut request = request.clone();
    request.launch.request_id = None;
    // Through a `Value`, so the fields are in one order.
    let body = serde_json::to_value(&request)
        .map(|value| value.to_string())
        .unwrap_or_default();
    hex::encode(sha2::Sha256::digest(body.as_bytes()))
}

impl SubagentManager {
    /// Spawns for a request that names a request id, at most once.
    ///
    /// Resends are joined while the first is still starting. After that the
    /// record is what answers, so an id holds across a restart for as long as
    /// its subagent is kept. A spawn that made nothing leaves no record, and
    /// the same id then tries again.
    pub(super) async fn spawn_once(
        &self,
        request_id: String,
        request: SpawnSubagentRequest,
        admission: rein_mcp::provider::ToolAdmission,
    ) -> Result<SubagentView, SubagentError> {
        let parent = request.parent_thread.clone();
        let held = {
            let records = self.inner.records.lock().await;
            [Some(parent.clone()), None].into_iter().any(|owner| {
                records.unknown_requests.contains(&owner)
                    || records
                        .reserved_requests
                        .contains(&(owner, request_id.clone()))
            })
        };
        if held {
            return Err(SubagentError::Conflict(
                "the subagent started by this request is awaiting journal repair".into(),
            ));
        }
        let wanted = fingerprint(&request);
        let key = format!("{parent}\n{request_id}");
        // A kept outcome could be stale (a failure since fixed): the record
        // decides, inside the run below, where no other spawn of this id can
        // be under way.
        self.inner.spawns.forget_finished(&key);
        let inner = Arc::clone(&self.inner);
        let started = self
            .inner
            .spawns
            .run(
                &key,
                || None,
                move || async move {
                    match inner.requested(&parent, &request_id).await {
                        Some(id) => Ok(id),
                        None => inner
                            .spawn(request, admission, super::SpawnPurpose::Delegation)
                            .await
                            .map(|view| view.subagent_id),
                    }
                },
            )
            .await
            .unwrap_or_else(|| {
                Err(SubagentError::Internal(
                    "the subagent's start ended without an answer".into(),
                ))
            })?;
        let same = {
            let records = self.inner.records.lock().await;
            records
                .get(started.as_str())
                .is_some_and(|record| record.request_hash.as_deref() == Some(wanted.as_str()))
        };
        if !same {
            return Err(SubagentError::Conflict(format!(
                "this request_id already started subagent {started} with other arguments; use a \
                 new request_id for a new subagent"
            )));
        }
        self.get(&started)
            .await
            .ok_or_else(|| Self::not_found(&started))
    }
}

impl Inner {
    /// The subagent `parent` started here under `request_id`.
    async fn requested(&self, parent: &ThreadId, request_id: &str) -> Option<SubagentId> {
        let records = self.records.lock().await;
        records
            .values()
            .find(|record| {
                record.origin.is_none()
                    && &record.view.parent_thread_id == parent
                    && record.view.launch.request_id.as_deref() == Some(request_id)
            })
            .map(|record| record.view.subagent_id.clone())
    }

    /// Gives a new child's thread the title its caller chose. The child
    /// already runs, so a failure keeps the title from its task.
    pub(super) async fn name_child(&self, child: &ThreadId, launch: &SubagentLaunch) {
        if let Some(title) = &launch.title
            && let Err(error) = self.threads.rename_thread(child, title).await
        {
            tracing::warn!(%error, "could not title a subagent's thread");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use rein_harness::{FakeHarness, Harness};
    use rein_protocol::{HarnessKind, HostId, SubagentIsolation, WorkGrant};

    use super::*;
    use crate::harnesses::StaticHarnessCatalog;
    use crate::threads::{NewThread, ThreadManager, ThreadManagerOptions};

    const MODES: [RuntimeMode; 4] = [
        RuntimeMode::Plan,
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::FullAccess,
    ];

    #[test]
    fn a_child_never_gets_more_than_its_parents_turn() {
        for (parent_reach, inherited) in MODES.into_iter().enumerate() {
            for (asked_reach, asked) in MODES.into_iter().enumerate().skip(1) {
                let launch = SubagentLaunch {
                    mode: Some(asked),
                    ..SubagentLaunch::default()
                };
                let spawned = spawn_mode(inherited, &launch);
                if asked_reach <= parent_reach {
                    assert_eq!(spawned.unwrap(), asked);
                } else {
                    let error = spawned.unwrap_err().to_string();
                    assert!(error.contains(mode_name(inherited)), "{error}");
                    // A parent narrowed since the launch narrows the child.
                    assert_eq!(later_mode(inherited, &launch), inherited);
                }
            }
            // No choice is the parent's mode; plan fits under every one.
            let none = SubagentLaunch::default();
            assert_eq!(spawn_mode(inherited, &none).unwrap(), inherited);
            let plan = SubagentLaunch {
                plan: true,
                ..SubagentLaunch::default()
            };
            assert_eq!(spawn_mode(inherited, &plan).unwrap(), RuntimeMode::Plan);
            assert_eq!(later_mode(inherited, &plan), RuntimeMode::Plan);
        }
    }

    #[test]
    fn plan_does_not_excuse_a_mode_that_is_too_wide() {
        let launch = SubagentLaunch {
            mode: Some(RuntimeMode::FullAccess),
            plan: true,
            ..SubagentLaunch::default()
        };
        assert!(spawn_mode(RuntimeMode::ApprovalRequired, &launch).is_err());
        assert_eq!(
            spawn_mode(RuntimeMode::FullAccess, &launch).unwrap(),
            RuntimeMode::Plan
        );
    }

    #[test]
    fn labels_and_ids_are_trimmed_and_bounded() {
        let launch = checked(SubagentLaunch {
            title: Some("  Review the diff ".into()),
            role: Some("   ".into()),
            request_id: Some(" req-1 ".into()),
            ..SubagentLaunch::default()
        })
        .unwrap();
        assert_eq!(launch.title.as_deref(), Some("Review the diff"));
        assert_eq!(launch.role, None);
        assert_eq!(launch.request_id.as_deref(), Some("req-1"));

        let refused = |launch: SubagentLaunch| checked(launch).unwrap_err().to_string();
        assert!(
            refused(SubagentLaunch {
                title: Some("two\nlines".into()),
                ..SubagentLaunch::default()
            })
            .contains("title")
        );
        assert!(
            refused(SubagentLaunch {
                role: Some("r".repeat(MAX_LABEL_CHARS + 1)),
                ..SubagentLaunch::default()
            })
            .contains("role")
        );
        for id in ["has space".to_owned(), "x".repeat(129)] {
            assert!(
                refused(SubagentLaunch {
                    request_id: Some(id),
                    ..SubagentLaunch::default()
                })
                .contains("request_id")
            );
        }
        assert!(
            refused(SubagentLaunch {
                mode: Some(RuntimeMode::Plan),
                ..SubagentLaunch::default()
            })
            .contains("plan: true")
        );
    }

    #[test]
    fn a_role_follows_the_task() {
        let launch = SubagentLaunch {
            role: Some("security reviewer".into()),
            ..SubagentLaunch::default()
        };
        let prompt = with_role("Read the diff".into(), &launch);
        assert!(prompt.starts_with("Read the diff\n"), "{prompt}");
        assert!(prompt.ends_with("security reviewer"), "{prompt}");
        assert_eq!(
            with_role("Read the diff".into(), &SubagentLaunch::default()),
            "Read the diff"
        );
    }

    /// A supervisor over a fake Claude, a fake Codex and one fake ACP agent.
    struct Bench {
        manager: SubagentManager,
        threads: Arc<ThreadManager>,
        parent: ThreadId,
        prompts: rein_harness::SentPrompts,
        data: tempfile::TempDir,
        workspace: tempfile::TempDir,
        catalog: Arc<StaticHarnessCatalog>,
    }

    async fn bench(parent_mode: RuntimeMode) -> Bench {
        let data = tempfile::tempdir().expect("data");
        let workspace = tempfile::tempdir().expect("workspace");
        let (codex, prompts) = FakeHarness::new()
            .with_kind(HarnessKind::Codex)
            .with_sent_prompts();
        let mut catalog = StaticHarnessCatalog::new();
        for harness in [
            Arc::new(FakeHarness::new()) as Arc<dyn Harness>,
            Arc::new(codex),
        ] {
            catalog.register(harness);
        }
        let catalog = Arc::new(catalog);
        let threads = Arc::new(
            ThreadManager::open(
                Arc::new(
                    crate::journal::SqliteJournal::in_memory()
                        .await
                        .expect("journal"),
                ),
                Arc::clone(&catalog) as Arc<dyn crate::harnesses::HarnessCatalog>,
                HostId::new("host_local"),
                ThreadManagerOptions::default(),
                None,
            )
            .await
            .expect("threads"),
        );
        let manager = SubagentManager::open(
            Arc::clone(&threads),
            Arc::clone(&catalog) as Arc<dyn crate::harnesses::HarnessCatalog>,
            data.path().to_path_buf(),
            super::super::SubagentOptions::default(),
        )
        .await
        .expect("subagents");
        manager.start();
        let parent = parent_thread(&threads, workspace.path(), parent_mode).await;
        Bench {
            manager,
            threads,
            parent,
            prompts,
            data,
            workspace,
            catalog,
        }
    }

    async fn parent_thread(
        threads: &ThreadManager,
        workspace: &Path,
        runtime_mode: RuntimeMode,
    ) -> ThreadId {
        threads
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: HostId::new("host_local"),
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: workspace.display().to_string(),
                model: "default".into(),
                prompt: "parent".into(),
                attachments: Vec::new(),
                runtime_mode,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("parent")
            .thread_id
    }

    impl Bench {
        fn request(&self, harness: HarnessKind, launch: SubagentLaunch) -> SpawnSubagentRequest {
            SpawnSubagentRequest {
                parent_thread: self.parent.clone(),
                task: "look into it".into(),
                harness: Some(harness),
                host: None,
                workspace: None,
                model: None,
                reasoning_effort: None,
                fast: None,
                isolation: SubagentIsolation::Shared,
                context: Default::default(),
                budget: Default::default(),
                launch,
            }
        }

        async fn mode_of(&self, view: &SubagentView) -> RuntimeMode {
            let child = view.child_thread_id.as_ref().expect("child");
            self.threads
                .thread_meta(child)
                .await
                .expect("child thread")
                .runtime_mode
        }

        async fn settle(&self, view: &SubagentView) {
            let done = self
                .manager
                .wait(&view.subagent_id, Duration::from_secs(10))
                .await
                .expect("wait");
            assert!(done.is_terminal(), "{done:?}");
        }
    }

    #[tokio::test]
    async fn a_stricter_child_stays_stricter_through_a_follow_up() {
        let bench = bench(RuntimeMode::FullAccess).await;
        let child = bench
            .manager
            .spawn(bench.request(
                HarnessKind::Codex,
                SubagentLaunch {
                    mode: Some(RuntimeMode::AutoAcceptEdits),
                    ..SubagentLaunch::default()
                },
            ))
            .await
            .expect("spawn");
        assert_eq!(bench.mode_of(&child).await, RuntimeMode::AutoAcceptEdits);
        bench.settle(&child).await;

        // The parent still has full access; the child does not get it back.
        bench
            .manager
            .follow_up(&child.subagent_id, "again", None)
            .await
            .expect("follow up");
        assert_eq!(bench.mode_of(&child).await, RuntimeMode::AutoAcceptEdits);
        bench.settle(&child).await;

        // A parent narrowed below the child's own limit narrows it further.
        bench
            .threads
            .set_thread_runtime_mode(&bench.parent, RuntimeMode::ApprovalRequired)
            .await
            .expect("supervise the parent");
        bench
            .manager
            .follow_up(&child.subagent_id, "once more", None)
            .await
            .expect("follow up");
        assert_eq!(bench.mode_of(&child).await, RuntimeMode::ApprovalRequired);
        bench.threads.shutdown().await;
    }

    #[tokio::test]
    async fn a_wider_mode_than_the_parent_or_its_grant_starts_nothing() {
        let bench = bench(RuntimeMode::FullAccess).await;
        let wide = SubagentLaunch {
            mode: Some(RuntimeMode::FullAccess),
            ..SubagentLaunch::default()
        };
        // The parent thread has full access, but this turn's grant does not.
        let error = bench
            .manager
            .spawn_admitted(
                bench.request(HarnessKind::Codex, wide.clone()),
                rein_mcp::provider::ToolAdmission {
                    turn_id: None,
                    grant: Some(WorkGrant {
                        family: "family".into(),
                        client_id: "client".into(),
                        ceiling: Some(RuntimeMode::ApprovalRequired),
                    }),
                    ceiling: None,
                },
            )
            .await
            .expect_err("wider than the grant");
        assert!(error.to_string().contains("approval_required"), "{error}");

        let supervised = parent_thread(
            &bench.threads,
            bench.workspace.path(),
            RuntimeMode::ApprovalRequired,
        )
        .await;
        let mut request = bench.request(HarnessKind::Codex, wide);
        request.parent_thread = supervised;
        assert!(matches!(
            bench.manager.spawn(request).await,
            Err(SubagentError::Invalid(_))
        ));
        assert!(bench.manager.list(None, true).await.is_empty());
        bench.threads.shutdown().await;
    }

    #[tokio::test]
    async fn plan_mode_is_chosen_apart_from_the_parents_mode() {
        let bench = bench(RuntimeMode::FullAccess).await;
        let plan = SubagentLaunch {
            plan: true,
            ..SubagentLaunch::default()
        };
        let child = bench
            .manager
            .spawn(bench.request(HarnessKind::ClaudeCode, plan.clone()))
            .await
            .expect("spawn");
        assert_eq!(bench.mode_of(&child).await, RuntimeMode::Plan);
        assert!(child.launch.plan);

        // Codex has no plan mode: refused before a record or a thread.
        let error = bench
            .manager
            .spawn(bench.request(HarnessKind::Codex, plan))
            .await
            .expect_err("no plan mode");
        assert!(matches!(error, SubagentError::Unsupported(_)), "{error}");
        assert!(error.to_string().contains("plan"), "{error}");
        assert_eq!(bench.manager.list(None, true).await.len(), 1);
        bench.threads.shutdown().await;
    }

    #[tokio::test]
    async fn a_title_names_the_child_thread_and_a_role_reaches_its_prompt() {
        let bench = bench(RuntimeMode::FullAccess).await;
        let child = bench
            .manager
            .spawn(bench.request(
                HarnessKind::Codex,
                SubagentLaunch {
                    title: Some("Retry audit".into()),
                    role: Some("security reviewer".into()),
                    ..SubagentLaunch::default()
                },
            ))
            .await
            .expect("spawn");
        assert_eq!(child.launch.title.as_deref(), Some("Retry audit"));
        assert_eq!(child.launch.role.as_deref(), Some("security reviewer"));
        assert_eq!(child.task, "look into it");
        let thread = child.child_thread_id.clone().expect("child");
        let title = bench
            .threads
            .thread_summary(&thread)
            .await
            .expect("summary")
            .title;
        assert_eq!(title, "Retry audit");
        bench.settle(&child).await;
        let sent = format!("{:?}", bench.prompts.get());
        assert!(sent.contains("security reviewer"), "{sent}");
        bench.threads.shutdown().await;
    }

    fn with_id(id: &str) -> SubagentLaunch {
        SubagentLaunch {
            request_id: Some(id.into()),
            ..SubagentLaunch::default()
        }
    }

    #[tokio::test]
    async fn a_quarantined_childs_request_id_cannot_start_new_work() {
        let bench = bench(RuntimeMode::FullAccess).await;
        let request = bench.request(HarnessKind::Codex, with_id("retry"));
        bench
            .manager
            .inner
            .records
            .lock()
            .await
            .reserved_requests
            .insert((Some(request.parent_thread.clone()), "retry".into()));
        assert!(matches!(
            bench.manager.spawn(request).await,
            Err(SubagentError::Conflict(_))
        ));
        // Neither the parent column nor the record was readable. The
        // same key still cannot be retried through another window.
        let request = bench.request(HarnessKind::Codex, with_id("unowned"));
        bench
            .manager
            .inner
            .records
            .lock()
            .await
            .reserved_requests
            .insert((None, "unowned".into()));
        assert!(matches!(
            bench.manager.spawn(request).await,
            Err(SubagentError::Conflict(_))
        ));
        let request = bench.request(HarnessKind::Codex, with_id("legacy"));
        bench
            .manager
            .inner
            .records
            .lock()
            .await
            .unknown_requests
            .insert(Some(request.parent_thread.clone()));
        assert!(matches!(
            bench.manager.spawn(request).await,
            Err(SubagentError::Conflict(_))
        ));
        assert!(bench.manager.list(None, true).await.is_empty());
    }

    #[tokio::test]
    async fn a_resent_request_answers_with_the_child_it_started() {
        let bench = bench(RuntimeMode::FullAccess).await;
        let request = bench.request(HarnessKind::Codex, with_id("req-1"));
        // At once, as a client that lost its connection resends.
        let (first, second) = tokio::join!(
            bench.manager.spawn(request.clone()),
            bench.manager.spawn(request.clone()),
        );
        let (first, second) = (first.expect("first"), second.expect("second"));
        assert_eq!(first.subagent_id, second.subagent_id);
        bench.settle(&first).await;

        // After it finished: the same child, as it is now.
        let again = bench.manager.spawn(request.clone()).await.expect("again");
        assert_eq!(again.subagent_id, first.subagent_id);
        assert!(again.is_terminal());

        // The same id for something else is a mistake, not a new child.
        let mut other = request.clone();
        other.task = "something else".into();
        assert!(matches!(
            bench.manager.spawn(other).await,
            Err(SubagentError::Conflict(_))
        ));
        assert_eq!(bench.manager.list(None, true).await.len(), 1);

        // Another id, and another parent's use of this one, are their own.
        bench
            .manager
            .spawn(bench.request(HarnessKind::Codex, with_id("req-2")))
            .await
            .expect("another id");
        let mut elsewhere = request.clone();
        elsewhere.parent_thread = parent_thread(
            &bench.threads,
            bench.workspace.path(),
            RuntimeMode::FullAccess,
        )
        .await;
        let elsewhere = bench
            .manager
            .spawn(elsewhere)
            .await
            .expect("another parent");
        assert_ne!(elsewhere.subagent_id, first.subagent_id);
        assert_eq!(bench.manager.list(None, true).await.len(), 3);

        // A restarted supervisor still knows the id.
        bench.manager.shutdown().await;
        let reopened = SubagentManager::open(
            Arc::clone(&bench.threads),
            Arc::clone(&bench.catalog) as Arc<dyn crate::harnesses::HarnessCatalog>,
            bench.data.path().to_path_buf(),
            super::super::SubagentOptions::default(),
        )
        .await
        .expect("reopen");
        let after = reopened.spawn(request).await.expect("after a restart");
        assert_eq!(after.subagent_id, first.subagent_id);
        bench.threads.shutdown().await;
    }

    #[tokio::test]
    async fn a_request_that_started_nothing_can_be_sent_again() {
        let bench = bench(RuntimeMode::FullAccess).await;
        // No OpenCode here.
        let request = bench.request(HarnessKind::Opencode, with_id("req-1"));
        assert!(bench.manager.spawn(request).await.is_err());
        bench
            .manager
            .spawn(bench.request(HarnessKind::Codex, with_id("req-1")))
            .await
            .expect("the id was never used up");
        bench.threads.shutdown().await;
    }
}
