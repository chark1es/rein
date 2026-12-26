//! Turns an edit removed stay out of `threads_read`, whatever cursor asks.

use std::sync::Arc;
use std::time::Duration;

use rein_harness::FakeHarness;
use rein_protocol::{HostId, RuntimeMode, Usage};

use super::*;
use crate::forge::ForgeService;
use crate::harnesses::StaticHarnessCatalog;
use crate::journal::{Journal, SqliteJournal};
use crate::mcp_server::{AgentToolSettingsStore, OAuthStore};
use crate::pr_links::{ForgePrSource, PrLinkService, ThreadWakeSink};
use crate::threads::{NewThread, ThreadManager, ThreadManagerOptions};

/// One thread that reads its own turns through the tool.
struct Setup {
    provider: AgentToolsProvider,
    scope: McpScope,
    thread: ThreadId,
    _dir: tempfile::TempDir,
}

impl Setup {
    /// A thread that ran one finished turn per prompt.
    async fn with_turns(prompts: &[&str]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = HostId::new("host_history");
        let journal: Arc<dyn Journal> =
            Arc::new(SqliteJournal::in_memory().await.expect("journal"));
        let manager = Arc::new(
            ThreadManager::open(
                Arc::clone(&journal),
                Arc::new(StaticHarnessCatalog::with(Arc::new(FakeHarness::new()))),
                host.clone(),
                ThreadManagerOptions {
                    tick_interval: Duration::from_secs(3600),
                    ..ThreadManagerOptions::default()
                },
                None,
            )
            .await
            .expect("manager"),
        );
        let forge = ForgeService::open(dir.path()).expect("forge");
        let grants = Arc::new(OAuthStore::open(dir.path()).expect("grants"));
        let pr_links = PrLinkService::new(
            journal,
            Arc::new(ForgePrSource::new(Arc::clone(&forge))),
            Arc::new(ThreadWakeSink::new(Arc::clone(&manager), grants)),
        );
        let provider = AgentToolsProvider::new(
            Arc::clone(&manager),
            pr_links,
            forge,
            Arc::new(AgentToolSettingsStore::open(dir.path(), host.clone())),
            Arc::new(Redactor::new()),
            host.clone(),
        );
        let (first, rest) = prompts.split_first().expect("a prompt");
        let thread = manager
            .create_thread(NewThread {
                thread_id: None,
                parent_thread_id: None,
                subagent_id: None,
                host: host.clone(),
                harness: HarnessKind::ClaudeCode,
                agent_id: None,
                workspace_path: dir.path().display().to_string(),
                model: "fake-model".into(),
                prompt: (*first).into(),
                attachments: Vec::new(),
                runtime_mode: RuntimeMode::FullAccess,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .expect("create")
            .thread_id;
        let setup = Self {
            scope: McpScope::harness(HarnessKind::ClaudeCode, host, Some(thread.clone())),
            provider,
            thread,
            _dir: dir,
        };
        setup.settle().await;
        for prompt in rest {
            setup.send(prompt).await;
        }
        setup
    }

    async fn settle(&self) {
        for _ in 0..1_000 {
            if !self.provider.manager.turn_in_flight(&self.thread).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the turn never finished");
    }

    async fn send(&self, prompt: &str) {
        self.provider
            .manager
            .send_message(&self.thread, prompt.into(), Vec::new())
            .await
            .expect("send");
        self.settle().await;
    }

    /// Edits `prompt` away, with everything after it.
    async fn edit(&self, prompt: &str) {
        let manager = &self.provider.manager;
        let item = manager
            .get_thread(&self.thread, 0)
            .await
            .expect("events")
            .events
            .into_iter()
            .find_map(|event| match event.event {
                Event::ItemCompleted {
                    item:
                        Item::Message {
                            item_id,
                            role: MessageRole::User,
                            text,
                            ..
                        },
                    ..
                } if text == prompt => Some(item_id),
                _ => None,
            })
            .expect("the prompt's item");
        manager
            .rewind_thread(&self.thread, &item, false)
            .await
            .expect("edit");
    }

    /// One page of turns: their prompts, and the cursor to older ones.
    async fn page(&self, before: Option<u64>, count: usize) -> (Vec<String>, Option<u64>) {
        let mut args = json!({"thread_id": self.thread, "view": "runs", "count": count});
        if let Some(before) = before {
            args["before_seq"] = json!(before);
        }
        let answer = self
            .provider
            .threads_read(&self.scope, &self.thread, &args)
            .await
            .unwrap_or_else(|error| panic!("{}", error.message))
            .structured_content
            .expect("structured");
        let prompts = answer["runs"]
            .as_array()
            .expect("runs")
            .iter()
            .map(|run| run["prompt"].as_str().expect("prompt").to_owned())
            .collect();
        (prompts, answer["earlier"]["before_seq"].as_u64())
    }

    async fn stop(self) {
        self.provider.manager.shutdown().await;
    }
}

#[tokio::test]
async fn a_cursor_from_before_an_edit_does_not_return_the_edited_turn() {
    let setup = Setup::with_turns(&["first", "second", "third"]).await;
    let (newest, cursor) = setup.page(None, 1).await;
    assert_eq!(newest, ["third"]);
    let cursor = cursor.expect("older turns");
    assert_eq!(setup.page(Some(cursor), 1).await.0, ["second"]);

    setup.edit("second").await;
    let (stale, older) = setup.page(Some(cursor), 1).await;
    assert!(stale.is_empty(), "{stale:?}");
    // The cursor still leads to the turn the edit kept.
    assert_eq!(setup.page(older, 1).await.0, ["first"]);
    assert_eq!(setup.page(Some(cursor), 5).await.0, ["first"]);

    // More turns after the edit do not bring it back.
    setup.send("second, edited").await;
    assert!(setup.page(Some(cursor), 1).await.0.is_empty());
    assert_eq!(setup.page(None, 5).await.0, ["first", "second, edited"]);
    setup.stop().await;
}

#[tokio::test]
async fn an_edit_below_the_page_removes_the_whole_page() {
    let setup = Setup::with_turns(&["first", "second", "third", "fourth"]).await;
    let cursor = setup.page(None, 1).await.1.expect("older turns");
    assert_eq!(setup.page(Some(cursor), 1).await.0, ["third"]);
    setup.edit("second").await;
    // The page holds only the third turn; the edited prompt is older.
    assert!(setup.page(Some(cursor), 1).await.0.is_empty());
    assert_eq!(setup.page(Some(cursor), 5).await.0, ["first"]);
    setup.stop().await;
}

#[tokio::test]
async fn an_edit_above_the_page_leaves_it_alone() {
    let setup = Setup::with_turns(&["first", "second", "third"]).await;
    let cursor = setup.page(None, 1).await.1.expect("older turns");
    setup.edit("third").await;
    assert_eq!(setup.page(Some(cursor), 1).await.0, ["second"]);
    setup.stop().await;
}

fn thread() -> ThreadId {
    ThreadId::new("th_other")
}

fn prompt(turn: &str, item: &str) -> Event {
    Event::ItemCompleted {
        thread_id: thread(),
        turn_id: TurnId::new(turn),
        item: Item::Message {
            item_id: item.into(),
            role: MessageRole::User,
            text: item.into(),
            attachments: Vec::new(),
        },
        at: None,
    }
}

fn completed(turn: &str) -> Event {
    Event::TurnCompleted {
        thread_id: thread(),
        turn_id: TurnId::new(turn),
        usage: Usage::default(),
        status: TurnStatus::Completed,
        changes: None,
        goal_continues: false,
    }
}

fn rewound(item: &str) -> Event {
    Event::ThreadRewound {
        thread_id: thread(),
        before_item_id: item.into(),
        files_restored: false,
        restore_id: None,
        at: Utc::now(),
    }
}

/// The turns left after a page's events and the ones after it.
fn turns_left(earlier: Option<u64>, page: Vec<Event>, later: Vec<Event>) -> Vec<String> {
    let mut runs = Runs {
        earlier,
        ..Runs::default()
    };
    for event in page {
        runs.apply(event);
    }
    for event in later {
        runs.apply_later(event);
    }
    runs.runs
        .iter()
        .map(|run| run.turn_id.to_string())
        .collect()
}

#[test]
fn a_late_row_does_not_bring_a_removed_turn_back() {
    let left = turns_left(
        None,
        vec![
            prompt("t1", "u1"),
            prompt("t2", "u2"),
            rewound("u2"),
            completed("t2"),
        ],
        Vec::new(),
    );
    assert_eq!(left, ["t1"]);
}

#[test]
fn an_edited_queued_prompt_keeps_the_turn_it_waited_behind() {
    // t2 was queued while t1 ran, and the cursor fell inside t1.
    let page = vec![prompt("t1", "u1")];
    let later = vec![prompt("t2", "u2"), completed("t1"), rewound("u2")];
    assert_eq!(turns_left(Some(1), page, later), ["t1"]);
}

#[test]
fn each_later_edit_is_applied_to_what_the_one_before_it_left() {
    let page = || vec![prompt("t2", "u2"), prompt("t3", "u3")];
    let edits = |last: &str| {
        vec![
            prompt("t4", "u4"),
            rewound("u3"),
            prompt("t5", "u5"),
            rewound(last),
        ]
    };
    assert_eq!(turns_left(Some(1), page(), edits("u5")), ["t2"]);
    assert!(turns_left(Some(1), page(), edits("u2")).is_empty());
    assert!(turns_left(Some(1), page(), edits("u1")).is_empty());
}
