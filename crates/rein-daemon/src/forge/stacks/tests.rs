//! Stack merges against a fake GitHub that keeps state, so each merge and each
//! new base shows in the reads that follow it.

use std::sync::{Arc, Mutex};

use chrono::Utc;
use rein_protocol::{ForgeAccount, ForgeCredentialSource, ForgeKind};
use serde_json::Value;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::*;

const PULLS: &str = "/api/v3/repos/acme/widget/pulls/";

#[derive(Clone)]
struct Pull {
    number: u32,
    head: &'static str,
    base: String,
    merged: bool,
    /// GitHub's `mergeable_state` once the pull request merges into `main`.
    on_main: &'static str,
}

#[derive(Default)]
struct Forge {
    pulls: Vec<Pull>,
    /// Every write, in order: `merge 1`, `base 2 main`.
    writes: Vec<String>,
    disconnect: Option<tokio::sync::watch::Sender<bool>>,
    reviews_missing: Option<u32>,
}

fn sha(number: u32) -> String {
    format!("{number:040x}")
}

struct FakeGitHub(Arc<Mutex<Forge>>);

impl Respond for FakeGitHub {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut forge = self.0.lock().unwrap();
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let answer = |body: Value| ResponseTemplate::new(200).set_body_json(body);
        let path = request.url.path();
        if path == "/api/graphql" {
            let query = body["query"].as_str().unwrap();
            return answer(
                json!({"data": {"repository": if query.contains("open: pullRequests") {
                    forge.list()
                } else if query.contains("viewerPermission") {
                    forge.lifecycle(&body["variables"]["number"])
                } else {
                    json!({})
                }}}),
            );
        }
        let Some(rest) = path.strip_prefix(PULLS) else {
            return ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"}));
        };
        let (number, action) = rest.split_once('/').unwrap_or((rest, ""));
        let number: u32 = number.parse().unwrap();
        match (request.method.as_str(), action) {
            ("GET", "reviews") if forge.reviews_missing == Some(number) => {
                ResponseTemplate::new(403)
            }
            ("GET", "reviews") => answer(json!([])),
            ("GET", "") => answer(forge.detail(number)),
            ("PATCH", "") => {
                let base = body["base"].as_str().unwrap().to_owned();
                forge.writes.push(format!("base {number} {base}"));
                forge.pull(number).base = base;
                answer(forge.detail(number))
            }
            ("PUT", "merge") => {
                assert_eq!(body["sha"], sha(number), "the pinned commit goes along");
                forge.writes.push(format!("merge {number}"));
                forge.pull(number).merged = true;
                if let Some(session) = forge.disconnect.take() {
                    session.send_replace(true);
                }
                answer(json!({"merged": true, "sha": sha(number + 100)}))
            }
            other => panic!("unexpected {other:?} for #{number}"),
        }
    }
}

impl Forge {
    fn pull(&mut self, number: u32) -> &mut Pull {
        self.pulls
            .iter_mut()
            .find(|pull| pull.number == number)
            .expect("a known pull request")
    }

    fn list(&self) -> Value {
        let nodes = |merged: bool| {
            self.pulls
                .iter()
                .filter(|pull| pull.merged == merged)
                .map(|pull| {
                    json!({
                        "number": pull.number, "title": format!("PR {}", pull.number),
                        "isDraft": false, "isCrossRepository": false,
                        "headRefName": pull.head, "headRefOid": sha(pull.number),
                        "baseRefName": pull.base,
                        "headRef": {"target": {"oid": sha(pull.number)}, "refUpdateRule": null},
                    })
                })
                .collect::<Vec<_>>()
        };
        json!({
            "defaultBranchRef": {"name": "main"},
            "open": {"pageInfo": {"hasNextPage": false, "endCursor": null}, "nodes": nodes(false)},
            "merged": {"nodes": nodes(true)},
        })
    }

    fn lifecycle(&mut self, number: &Value) -> Value {
        let number = u32::try_from(number.as_u64().unwrap()).unwrap();
        json!({
            "viewerPermission": "WRITE",
            "viewerDefaultMergeMethod": "SQUASH",
            "mergeCommitAllowed": true, "squashMergeAllowed": true, "rebaseMergeAllowed": true,
            "pullRequest": {
                "id": format!("PR_{number}"),
                "state": if self.pull(number).merged { "MERGED" } else { "OPEN" },
                "headRefOid": sha(number),
                "mergeable": "MERGEABLE",
                "mergeStateStatus": if self.reviews_missing == Some(number) { "BEHIND" } else { "CLEAN" },
            },
        })
    }

    fn detail(&mut self, number: u32) -> Value {
        let pull = self.pull(number).clone();
        json!({
            "number": number, "title": format!("PR {number}"),
            "state": if pull.merged { "closed" } else { "open" },
            "merged": pull.merged, "draft": false, "mergeable": true,
            "mergeable_state": if pull.base == "main" { pull.on_main } else { "clean" },
            "user": {"login": "alice"},
            "head": {"ref": pull.head, "sha": sha(number)},
            "base": {"ref": pull.base, "sha": sha(0)},
            "created_at": "2026-11-12T09:00:00Z", "updated_at": "2026-11-12T10:00:00Z",
        })
    }
}

struct Fixture {
    data: tempfile::TempDir,
    service: Arc<ForgeService>,
    forge: Arc<Mutex<Forge>>,
    repo: ForgeRepoRef,
    _server: MockServer,
}

/// `a` (#1) on main, `b` (#2) on `a`, and `c` (#3) on `b`.
async fn fixture() -> Fixture {
    let pull = |number, head, base: &str| Pull {
        number,
        head,
        base: base.into(),
        merged: false,
        on_main: "clean",
    };
    let forge = Arc::new(Mutex::new(Forge {
        pulls: vec![pull(1, "a", "main"), pull(2, "b", "a"), pull(3, "c", "b")],
        writes: Vec::new(),
        disconnect: None,
        reviews_missing: None,
    }));
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(FakeGitHub(Arc::clone(&forge)))
        .mount(&server)
        .await;
    let data = tempfile::tempdir().expect("data dir");
    let service = ForgeService::open(data.path()).expect("forge service");
    service.shutdown();
    // Handed in as a ready client, so no test token reaches the keychain.
    let client = rein_forge::GitHubClient::new(&server.uri(), "tok-test", 6000).expect("client");
    service
        .clients
        .write()
        .unwrap()
        .insert("acct".into(), Arc::new(client));
    service
        .insert_account(ForgeAccount {
            account_id: "acct".into(),
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            username: Some("alice".into()),
            display_name: None,
            scopes: Vec::new(),
            source: ForgeCredentialSource::Pat,
            created_at: Utc::now(),
        })
        .expect("insert account");
    let repo = ForgeRepoRef {
        forge: ForgeKind::GitHub,
        base_url: server.uri(),
        owner: "acme".into(),
        repo: "widget".into(),
    };
    Fixture {
        data,
        service,
        forge,
        repo,
        _server: server,
    }
}

fn pin(number: u32, base: &str) -> ForgeStackPin {
    ForgeStackPin {
        number,
        head_sha: sha(number),
        base_branch: base.into(),
    }
}

impl Fixture {
    async fn merge(
        &self,
        pins: &[ForgeStackPin],
        method: ForgeLifecycleMergeMethod,
    ) -> Result<ForgeStackOutcome> {
        self.service
            .merge_pr_stack(Some("acct"), &self.repo, "main", pins, method)
            .await
    }

    fn writes(&self) -> Vec<String> {
        self.forge.lock().unwrap().writes.clone()
    }

    fn audited(&self) -> Vec<String> {
        std::fs::read_to_string(self.data.path().join(crate::forge::AUDIT_FILE))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let entry: Value = serde_json::from_str(line).unwrap();
                format!("{} {}", entry["action"].as_str().unwrap(), entry["number"])
            })
            .collect()
    }
}

fn statuses(outcome: &ForgeStackOutcome) -> Vec<(u32, ForgeStackStepStatus)> {
    outcome
        .steps
        .iter()
        .map(|step| (step.number, step.status))
        .collect()
}

use ForgeStackStepStatus::{Done, Failed, NotStarted};

#[tokio::test]
async fn closing_the_app_after_the_first_merge_still_retargets_and_merges_the_next_layer() {
    let fixture = fixture().await;
    let body = rein_protocol::ClientRequest::ForgeMergePrStack {
        account_id: Some("acct".into()),
        repo: fixture.repo.clone(),
        base_branch: "main".into(),
        pins: vec![pin(1, "main"), pin(2, "a")],
        method: ForgeLifecycleMergeMethod::Squash,
    };
    crate::server::disconnected_forge_write(fixture.service.clone(), body, |session| {
        fixture.forge.lock().unwrap().disconnect = Some(session);
    })
    .await;
    assert_eq!(
        fixture.writes(),
        ["merge 1", "base 2 main", "merge 2", "base 3 main"]
    );
}

#[tokio::test]
async fn a_known_review_gap_in_the_second_layer_stops_the_first_merge() {
    let fixture = fixture().await;
    fixture.forge.lock().unwrap().reviews_missing = Some(2);
    let error = fixture
        .merge(
            &[pin(1, "main"), pin(2, "a")],
            ForgeLifecycleMergeMethod::Squash,
        )
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("#2 has reviews that could not all be read"),
        "{error}"
    );
    assert!(fixture.writes().is_empty());
}

#[tokio::test]
async fn a_prefix_merges_bottom_up_and_the_rest_moves_onto_the_base() {
    let fixture = fixture().await;
    let outcome = fixture
        .merge(
            &[pin(1, "main"), pin(2, "a")],
            ForgeLifecycleMergeMethod::Squash,
        )
        .await
        .unwrap();
    assert!(outcome.complete, "{outcome:?}");
    assert_eq!(statuses(&outcome), [(1, Done), (2, Done)]);
    assert_eq!(outcome.steps[0].commit, Some(sha(101)));
    // #2 never merges while it still points at #1's branch.
    assert_eq!(
        fixture.writes(),
        ["merge 1", "base 2 main", "merge 2", "base 3 main"]
    );
    assert_eq!(
        fixture.audited(),
        [
            "pr.merged 1",
            "pr.retargeted 2",
            "pr.merged 2",
            "pr.retargeted 3"
        ]
    );
}

#[tokio::test]
async fn a_blocked_layer_stops_the_merge_and_says_what_is_done() {
    let fixture = fixture().await;
    fixture.forge.lock().unwrap().pull(2).on_main = "blocked";
    let pins = [pin(1, "main"), pin(2, "a"), pin(3, "b")];
    let outcome = fixture
        .merge(&pins, ForgeLifecycleMergeMethod::Merge)
        .await
        .unwrap();
    assert!(!outcome.complete);
    assert_eq!(
        statuses(&outcome),
        [(1, Done), (2, Failed), (3, NotStarted)]
    );
    let why = outcome.steps[1].message.as_deref().unwrap();
    assert!(why.contains("blocked"), "{why}");
    assert_eq!(fixture.writes(), ["merge 1", "base 2 main"]);
}

#[tokio::test]
async fn a_refusal_before_the_first_merge_writes_nothing() {
    let fixture = fixture().await;
    let mut moved = pin(2, "a");
    moved.head_sha = sha(77);
    let refused = [
        // Someone pushed to the second layer.
        fixture
            .merge(&[pin(1, "main"), moved], ForgeLifecycleMergeMethod::Squash)
            .await,
        // The bottom layer is left out.
        fixture
            .merge(&[pin(2, "a")], ForgeLifecycleMergeMethod::Squash)
            .await,
        // A rebase would bring #1's commits in twice.
        fixture
            .merge(
                &[pin(1, "main"), pin(2, "a")],
                ForgeLifecycleMergeMethod::Rebase,
            )
            .await,
        fixture.merge(&[], ForgeLifecycleMergeMethod::Squash).await,
    ];
    assert!(refused.iter().all(Result::is_err), "{refused:?}");

    fixture.forge.lock().unwrap().pull(1).on_main = "dirty";
    let error = fixture
        .merge(
            &[pin(1, "main"), pin(2, "a")],
            ForgeLifecycleMergeMethod::Squash,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("conflicts"), "{error}");
    assert!(fixture.writes().is_empty());
    assert!(fixture.audited().is_empty());
}

/// A merge whose answer was lost is never called a refusal.
#[test]
fn a_lost_answer_may_have_merged() {
    let lost = |error| may_have_happened(&ForgeServiceError::Forge(error));
    assert!(lost(ForgeError::Unanswered("timed out".into())));
    assert!(!lost(ForgeError::Conflict("the head moved".into())));
}

#[tokio::test]
async fn a_restack_needs_the_repository_as_a_project() {
    let fixture = fixture().await;
    let pins = [pin(1, "main"), pin(2, "a"), pin(3, "b")];
    let error = fixture
        .service
        .restack_prs(Some("acct"), &[], &fixture.repo, 2, "main", &pins)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("add it as a project"), "{error}");
    assert!(fixture.writes().is_empty());
}

#[test]
fn one_stack_change_runs_at_a_time_in_a_repository() {
    let repo = |name: &str| ForgeRepoRef {
        forge: ForgeKind::GitHub,
        base_url: "https://turn.example".into(),
        owner: "acme".into(),
        repo: name.into(),
    };
    let turn = Turn::take(&repo("widget")).expect("free");
    assert!(Turn::take(&repo("Widget")).is_err());
    assert!(Turn::take(&repo("gadget")).is_ok());
    drop(turn);
    assert!(Turn::take(&repo("widget")).is_ok());
}
