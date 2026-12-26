//! A coding agent as one council reviewer: a supervised child in the shared
//! checkout that answers in one turn.
//!
//! A reviewer is told to use no tools, so one that asks for an approval is
//! stopped rather than left for the person to answer. Its reply goes back
//! through the review, so its end never wakes the parent as well.

use std::time::Duration;

use rein_mcp::provider::{ToolAdmission, ToolCallContext};
use rein_protocol::mcp::CouncilReviewer;
use rein_protocol::{
    RuntimeMode, SpawnSubagentRequest, SubagentBudget, SubagentContext, SubagentId,
    SubagentIsolation, SubagentLaunch, SubagentState, SubagentView,
};
use tokio::sync::oneshot;

use super::{INTERIM_NOTE, SubagentError, SubagentManager};
use crate::text_generation::{COUNCIL_REVIEW_TIMEOUT, council_timeout, council_work};

/// Room for a harness's own prompt and tools, the largest work and an answer.
const REVIEW_TOKENS: u64 = 150_000;
/// How often a running reviewer is looked at.
const POLL: Duration = Duration::from_millis(100);

impl SubagentManager {
    /// Returns the coding agent's raw reply or error for the council report
    /// to mask before truncating it.
    ///
    /// The child is stopped when the review runs out of time, the call is
    /// cancelled or this future is dropped.
    pub(crate) async fn council_review(
        &self,
        context: &ToolCallContext,
        reviewer: &CouncilReviewer,
        instruction: &str,
        work: &str,
    ) -> Result<String, String> {
        self.council_review_within(COUNCIL_REVIEW_TIMEOUT, context, reviewer, instruction, work)
            .await
    }

    async fn council_review_within(
        &self,
        limit: Duration,
        context: &ToolCallContext,
        reviewer: &CouncilReviewer,
        instruction: &str,
        work: &str,
    ) -> Result<String, String> {
        let review = async {
            let request = Self::council_request(context, reviewer, instruction, work)?;
            // Dropped with this future, which tells the task below to stop.
            let (_waiting, gone) = oneshot::channel();
            let manager = self.clone();
            let admission = context.admission.clone();
            // Run apart, so a child that is only just starting when the
            // caller goes away is still stopped.
            tokio::spawn(async move { manager.run_reviewer(request, admission, gone).await })
                .await
                .unwrap_or_else(|_| Err("the review ended unexpectedly; try again".into()))
        };
        tokio::select! {
            biased;
            () = context.cancel.cancelled() => Err("the review was cancelled".into()),
            reply = tokio::time::timeout(limit, review) => {
                reply.unwrap_or_else(|_| Err(council_timeout(limit)))
            }
        }
    }

    fn council_request(
        context: &ToolCallContext,
        reviewer: &CouncilReviewer,
        instruction: &str,
        work: &str,
    ) -> Result<SpawnSubagentRequest, String> {
        let CouncilReviewer::Harness {
            harness,
            model,
            agent_id,
        } = reviewer
        else {
            return Err("this reviewer is a text generator, not a coding agent".into());
        };
        let work = council_work(work)?;
        let parent = context.scope.thread_id.clone().ok_or(
            "a coding agent can review only for a session bound to a thread; call the council \
             from a thread or choose text generators",
        )?;
        Ok(SpawnSubagentRequest {
            parent_thread: parent,
            task: instruction.to_owned(),
            harness: Some(*harness),
            host: None,
            workspace: None,
            model: Some(model.clone()),
            reasoning_effort: None,
            fast: None,
            isolation: SubagentIsolation::Shared,
            context: SubagentContext::Summary { summary: work },
            budget: SubagentBudget {
                max_turns: Some(1),
                max_wall_time_secs: Some(COUNCIL_REVIEW_TIMEOUT.as_secs()),
                max_tokens: Some(REVIEW_TOKENS),
            },
            launch: SubagentLaunch {
                title: Some("Council review".into()),
                mode: Some(RuntimeMode::ApprovalRequired),
                agent_id: agent_id.clone(),
                ..SubagentLaunch::default()
            },
        })
    }

    /// Runs one reviewer to its end, or stops it once `gone` resolves.
    async fn run_reviewer(
        &self,
        mut request: SpawnSubagentRequest,
        admission: ToolAdmission,
        gone: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        // Already running in a detached task, so we keep the id even if
        // the caller goes away while the child starts.
        request.launch = super::launch::checked(request.launch).map_err(spawn_error)?;
        let id = self
            .inner
            .spawn(request, admission, super::SpawnPurpose::Council)
            .await
            .map_err(spawn_error)?
            .subagent_id;
        let seen = tokio::select! {
            biased;
            _ = gone => None,
            view = self.reviewer_settled(&id) => view,
        };
        let reply = match &seen {
            Some(view) => {
                let over_budget = {
                    let records = self.inner.records.lock().await;
                    records
                        .get(id.as_str())
                        .and_then(|record| record.budget_error.clone())
                };
                council_reply(view, over_budget)
            }
            None => Err("the review was stopped".into()),
        };
        if !seen.is_some_and(|view| view.is_terminal())
            && let Err(error) = self.cancel(&id).await
        {
            tracing::warn!(%error, subagent = %id, "could not stop a council reviewer");
        }
        // The review carries the outcome; the parent is not woken for it.
        self.note_result_read(&id).await;
        reply
    }

    /// Waits until the reviewer ended or cannot go on by itself.
    async fn reviewer_settled(&self, id: &SubagentId) -> Option<SubagentView> {
        loop {
            let view = self.get(id).await?;
            if view.is_terminal()
                || matches!(
                    view.state,
                    SubagentState::AwaitingApproval | SubagentState::Scheduled
                )
            {
                return Some(view);
            }
            tokio::time::sleep(POLL).await;
        }
    }
}

/// The reply of a reviewer that finished its one turn, or why there is none.
fn council_reply(view: &SubagentView, over_budget: Option<String>) -> Result<String, String> {
    let result = view.result.as_ref();
    let because = |what: &str| {
        let detail = over_budget
            .as_deref()
            .or_else(|| result.and_then(|result| result.error.as_deref()))
            .unwrap_or_default()
            .trim();
        if detail.is_empty() {
            format!("{what}; open its thread for details")
        } else {
            format!("{what}: {detail}")
        }
    };
    match view.state {
        SubagentState::Completed if over_budget.is_none() => {}
        SubagentState::Completed | SubagentState::BudgetExceeded => {
            return Err(because("the reviewer went over its budget"));
        }
        SubagentState::AwaitingApproval => {
            return Err(
                "the reviewer asked for an approval instead of answering, so it was stopped; try \
                 again or choose another model"
                    .into(),
            );
        }
        SubagentState::Scheduled => {
            return Err(
                "the reviewer reached a usage limit; try again after it resets or choose another \
                 reviewer"
                    .into(),
            );
        }
        SubagentState::Cancelled => return Err("the reviewer was stopped".into()),
        SubagentState::Failed | SubagentState::Starting | SubagentState::Running => {
            return Err(because("the reviewer failed"));
        }
    }
    let text = result.map(|result| result.text.as_str()).unwrap_or("");
    if text.trim().is_empty() {
        return Err("the reviewer returned no answer; try again or choose another model".into());
    }
    if text.ends_with(INTERIM_NOTE) {
        return Err("the reviewer ended before its work was done; try again".into());
    }
    Ok(text.to_owned())
}

fn spawn_error(error: SubagentError) -> String {
    format!("the reviewer did not start: {error}. {}", error.hint())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rein_harness::{FakeHarness, HarnessEvent};
    use rein_mcp::session::McpScope;
    use rein_protocol::{ApprovalKind, HarnessKind, HostId};

    use super::super::tests::finished;
    use super::*;
    use crate::harnesses::{HarnessCatalog, StaticHarnessCatalog};
    use crate::threads::{NewThread, ThreadManager, ThreadManagerOptions};

    struct Bench {
        manager: SubagentManager,
        threads: Arc<ThreadManager>,
        context: ToolCallContext,
        _dirs: [tempfile::TempDir; 2],
    }

    /// A Claude Code parent with full access, with `codex` to review for it.
    async fn bench(codex: FakeHarness) -> Bench {
        let data = tempfile::tempdir().expect("data");
        let workspace = tempfile::tempdir().expect("workspace");
        let mut catalog = StaticHarnessCatalog::new();
        catalog.register(Arc::new(FakeHarness::new()));
        catalog.register(Arc::new(codex.with_kind(HarnessKind::Codex)));
        let catalog: Arc<dyn HarnessCatalog> = Arc::new(catalog);
        let host = HostId::new("host_local");
        let threads = Arc::new(
            ThreadManager::open(
                Arc::new(
                    crate::journal::SqliteJournal::in_memory()
                        .await
                        .expect("journal"),
                ),
                Arc::clone(&catalog),
                host.clone(),
                ThreadManagerOptions::default(),
                None,
            )
            .await
            .expect("threads"),
        );
        let manager = SubagentManager::in_memory(
            Arc::clone(&threads),
            catalog,
            data.path().to_path_buf(),
            super::super::SubagentOptions::default(),
        )
        .await
        .expect("subagents");
        manager.start();
        let parent = threads
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: host.clone(),
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: workspace.path().display().to_string(),
                model: "default".into(),
                prompt: "parent".into(),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::FullAccess,
                reasoning_effort: Some("high".into()),
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("parent")
            .thread_id;
        let scope = McpScope::harness(HarnessKind::ClaudeCode, host, Some(parent));
        Bench {
            manager,
            threads,
            context: ToolCallContext::new(scope, "rein", Duration::from_secs(60)),
            _dirs: [data, workspace],
        }
    }

    fn codex() -> CouncilReviewer {
        CouncilReviewer::Harness {
            harness: HarnessKind::Codex,
            model: "default".into(),
            agent_id: None,
        }
    }

    impl Bench {
        async fn only_child(&self) -> Option<SubagentView> {
            let mut children = self.manager.list(None, true).await;
            assert!(children.len() <= 1, "{children:?}");
            children.pop()
        }

        async fn child_is(&self, state: SubagentState) {
            tokio::time::timeout(Duration::from_secs(20), async {
                while self.only_child().await.map(|child| child.state) != Some(state) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the child's state");
        }
    }

    #[tokio::test]
    async fn a_supervised_child_answers_once_and_wakes_nobody() {
        let bench = bench(FakeHarness::new()).await;
        let reviewer = CouncilReviewer::Harness {
            harness: HarnessKind::ClaudeCode,
            model: "default".into(),
            agent_id: None,
        };
        let reply = bench
            .manager
            .council_review(&bench.context, &reviewer, "Score it.", "the diff")
            .await
            .expect("reply");
        // The fake answers with its prompt.
        assert!(reply.contains("Score it."), "{reply}");
        assert!(
            reply.contains(&council_work("the diff").unwrap()),
            "{reply}"
        );
        let child = bench.only_child().await.expect("child");
        assert_eq!(child.context, SubagentContext::None);
        assert!(!child.task.contains("the diff"));
        assert_eq!(child.state, SubagentState::Completed);
        assert_eq!(child.isolation, SubagentIsolation::Shared);
        assert_eq!(child.budget.max_turns, Some(1));
        let thread = child.child_thread_id.as_ref().expect("thread");
        let meta = bench.threads.thread_meta(thread).await.expect("meta");
        assert_eq!(meta.runtime_mode, RuntimeMode::ApprovalRequired);
        assert_eq!(meta.reasoning_effort, None);
        assert!(!meta.fast);
        let owed = bench.manager.inner.records.lock().await[child.subagent_id.as_str()].wake_owed;
        assert!(!owed);
        bench.threads.shutdown().await;
    }

    #[tokio::test]
    async fn a_reviewer_that_asks_for_an_approval_is_stopped() {
        let asks = FakeHarness::with_events(vec![HarnessEvent::ApprovalRequested {
            approval_id: "appr_1".into(),
            kind: ApprovalKind::Command,
            prompt: "Run `ls`?".into(),
            options: Vec::new(),
            native_subagent: None,
            questions: Vec::new(),
        }]);
        let bench = bench(asks).await;
        let error = bench
            .manager
            .council_review(&bench.context, &codex(), "Score it.", "the diff")
            .await
            .unwrap_err();
        assert!(error.contains("approval"), "{error}");
        bench.child_is(SubagentState::Cancelled).await;
        bench.threads.shutdown().await;
    }

    #[tokio::test]
    async fn running_out_of_time_or_being_cancelled_stops_the_child() {
        for cancelled in [false, true] {
            let (slow, _gate) = FakeHarness::new().with_completion_gate();
            let bench = bench(slow).await;
            let limit = Duration::from_secs(if cancelled { 30 } else { 1 });
            let reviewer = codex();
            let review = bench.manager.council_review_within(
                limit,
                &bench.context,
                &reviewer,
                "Score it.",
                "the diff",
            );
            let cancel = async {
                if cancelled {
                    bench.child_is(SubagentState::Running).await;
                    bench.context.cancel.cancel();
                }
            };
            let (reply, ()) = tokio::join!(review, cancel);
            let error = reply.unwrap_err();
            let expected = if cancelled { "cancelled" } else { "1 seconds" };
            assert!(error.contains(expected), "{error}");
            bench.child_is(SubagentState::Cancelled).await;
            bench.threads.shutdown().await;
        }
    }

    #[tokio::test]
    async fn a_dropped_review_stops_its_child() {
        let (slow, _gate) = FakeHarness::new().with_completion_gate();
        let bench = bench(slow).await;
        let reviewer = codex();
        tokio::select! {
            reply = bench.manager.council_review(
                &bench.context,
                &reviewer,
                "Score it.",
                "the diff",
            ) => panic!("{reply:?}"),
            () = bench.child_is(SubagentState::Running) => {}
        }
        bench.child_is(SubagentState::Cancelled).await;
        bench.threads.shutdown().await;
    }

    #[test]
    fn only_a_finished_answer_is_a_reply() {
        let view = |state, text: &str, error| finished("sa_1", state, text, error);
        let done = view(SubagentState::Completed, "{\"score\": 9}", None);
        assert_eq!(council_reply(&done, None).as_deref(), Ok("{\"score\": 9}"));
        assert!(council_reply(&done, Some("token budget".into())).is_err());
        assert!(council_reply(&view(SubagentState::Completed, " ", None), None).is_err());
        let interim = format!("{{\"score\": 9}}\n\n{INTERIM_NOTE}");
        assert!(council_reply(&view(SubagentState::Completed, &interim, None), None).is_err());
        for state in [
            SubagentState::Failed,
            SubagentState::Cancelled,
            SubagentState::BudgetExceeded,
            SubagentState::Scheduled,
        ] {
            assert!(council_reply(&view(state, "{\"score\": 10}", None), None).is_err());
        }
        let failed = view(SubagentState::Failed, "", Some("not signed in"));
        let error = council_reply(&failed, None).unwrap_err();
        assert!(error.contains("not signed in"), "{error}");
    }
}
