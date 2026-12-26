//! What one watcher already knows beyond its last snapshot.
//!
//! Most changes show as a difference between two reads. The ones here do not:
//! "nothing has reported for a quarter of an hour" needs a clock, "all checks
//! passed" must not repeat while checks register one by one, and a comment a
//! truncated read left out is not new when it comes back.
//!
//! The memory lives inside the watcher's baseline snapshot, so an undelivered
//! wake that puts the old baseline back puts the memory back with it.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, TimeDelta, Utc};
use rein_protocol::{ForgeCheckStatus, ForgeKind, ForgeMergeable, ForgePrState};

use super::remarks::{
    bare_login, edit_excerpt, excerpt, is_progress_only, meaningful_text, pre_merge_failures,
    rewrites_status,
};
use super::{PrSnapshot, WatchEvent, has_reported_checks, review_key, same_login};

/// How long a head commit may go without any check before the agent is told.
pub(super) const NO_CHECKS_AFTER: TimeDelta = TimeDelta::minutes(15);

/// See the module documentation.
#[derive(Clone, Debug, Default)]
pub(super) struct WatchMemory {
    /// When this watcher took its baseline. `None` only while it is taken.
    since: Option<DateTime<Utc>>,
    /// When a read first found the current head without any check.
    no_checks_since: Option<DateTime<Utc>>,
    /// The agent was told that the current head has no checks.
    no_checks_told: bool,
    /// The agent was told that about any head.
    no_checks_told_before: bool,
    /// Some head reported a check while this watch ran.
    checks_seen: bool,
    /// Checks of the current head that were part of an "all passed" state the
    /// agent knows about.
    passed: BTreeSet<String>,
    /// Approvals of the current head the agent was told about.
    holds: BTreeSet<String>,
    /// The agent knows the branch is behind its base.
    behind: bool,
    /// The newest merge queue removal, once a read could say: `Some(None)`
    /// means it had none.
    removal: Option<Option<String>>,
    comments: HashMap<String, KnownText>,
    reviews: HashMap<String, String>,
}

/// The last version of a comment that was more than a progress notice.
#[derive(Clone, Debug)]
struct KnownText {
    text: String,
    failures: Option<String>,
}

/// One thing that waits for a person, and what tells it apart from others.
struct Hold {
    key: String,
    label: String,
}

impl WatchMemory {
    /// The memory a new watcher starts with: everything in `snapshot` is old
    /// news, except an outstanding approval or required base update.
    /// Either can wait indefinitely without changing.
    pub(super) fn start(snapshot: &PrSnapshot, now: DateTime<Utc>) -> Self {
        let mut memory = Self::default();
        // Without a viewer the texts are still recorded; the events are old
        // news either way.
        memory.advance(snapshot, "", false, None, now);
        memory.holds.clear();
        memory.behind = false;
        memory.since = Some(now);
        memory
    }

    /// Carries over what a repeated `watch` call must not reset: approvals
    /// already reported and the wait for the first check, both only while the
    /// head commit is the same.
    pub(super) fn resume(&mut self, earlier: &Self) {
        self.holds.clone_from(&earlier.holds);
        self.behind = earlier.behind;
        self.no_checks_told = earlier.no_checks_told;
        self.no_checks_told_before = earlier.no_checks_told_before;
        self.checks_seen |= earlier.checks_seen;
        if self.no_checks_since.is_some() {
            self.no_checks_since = earlier.no_checks_since.or(self.no_checks_since);
        }
    }

    /// Takes in one read and returns what is new in it.
    pub(super) fn advance(
        &mut self,
        next: &PrSnapshot,
        url: &str,
        new_head: bool,
        viewer: Option<&str>,
        now: DateTime<Utc>,
    ) -> Vec<WatchEvent> {
        if new_head {
            self.no_checks_since = None;
            self.no_checks_told = false;
            self.passed.clear();
            self.holds.clear();
            self.behind = false;
        }
        let mut events = Vec::new();
        let waiting = self.approvals(next, url, &mut events);
        self.passing(next, url, waiting, &mut events);
        self.missing_checks(next, url, waiting, now, &mut events);
        self.outdated(next, url, &mut events);
        self.queue(next, url, &mut events);
        if matches!(
            next.summary.state,
            ForgePrState::Merged | ForgePrState::Closed
        ) {
            // The end of the PR is the news; none of this can be acted on.
            events.clear();
        }
        self.remarks(next, url, viewer, &mut events);
        events
    }

    /// Checks and runs that wait for a person. Returns whether any do.
    fn approvals(&mut self, next: &PrSnapshot, url: &str, events: &mut Vec<WatchEvent>) -> bool {
        let holds = holds(next);
        let waiting = !holds.is_empty();
        let new: Vec<&Hold> = holds
            .iter()
            .filter(|hold| !self.holds.iter().any(|told| same_hold(told, &hold.key)))
            .collect();
        if !new.is_empty() {
            events.push(WatchEvent::AwaitingApproval {
                names: new.iter().map(|hold| hold.label.clone()).collect(),
                url: url.to_owned(),
            });
        }
        let keys = holds.into_iter().map(|hold| hold.key);
        if next.summary.repo.forge == ForgeKind::GitHub && next.signals.approvals.is_none() {
            // The runs could not be read, so a hold this read lacks may still
            // be there. Forgetting it would report it again.
            self.holds.extend(keys);
        } else {
            self.holds = keys.collect();
        }
        waiting
    }

    /// All observed checks passed, where none is marked required. Required
    /// checks have their own event, which says more.
    fn passing(
        &mut self,
        next: &PrSnapshot,
        url: &str,
        waiting: bool,
        events: &mut Vec<WatchEvent>,
    ) {
        let checks = &next.checks.checks;
        if checks.iter().any(|check| check.status.is_failure()) {
            // Passing after a failure is news again.
            self.passed.clear();
            return;
        }
        let all_passed = has_reported_checks(&next.checks)
            && checks.iter().all(|check| check.status.is_success())
            && !waiting;
        if !all_passed {
            return;
        }
        // Checks register one after another. Only a name that was not part of
        // an earlier pass is news, so a list that varies cannot wake twice.
        let grew = checks
            .iter()
            .any(|check| !self.passed.contains(&check.name));
        self.passed
            .extend(checks.iter().map(|check| check.name.clone()));
        if grew && !checks.iter().any(|check| check.required == Some(true)) {
            events.push(WatchEvent::ObservedChecksPassed {
                count: checks.len(),
                none_required: checks.iter().all(|check| check.required == Some(false)),
                url: url.to_owned(),
            });
        }
    }

    /// No check has reported for this head after [`NO_CHECKS_AFTER`].
    ///
    /// A repository without CI looks the same as CI that never started, so
    /// where nothing suggests checks are coming this is said once per watch
    /// instead of after every push.
    fn missing_checks(
        &mut self,
        next: &PrSnapshot,
        url: &str,
        waiting: bool,
        now: DateTime<Utc>,
        events: &mut Vec<WatchEvent>,
    ) {
        if has_reported_checks(&next.checks) {
            self.checks_seen = true;
            self.no_checks_since = None;
            return;
        }
        if waiting {
            // The approval explains the silence. The wait starts after it.
            self.no_checks_since = None;
            return;
        }
        let since = *self.no_checks_since.get_or_insert(now);
        let waited = now - since;
        let expected: Vec<String> = next
            .checks
            .checks
            .iter()
            .map(|check| check.name.clone())
            .collect();
        let likely = self.checks_seen || !expected.is_empty();
        if self.no_checks_told
            || waited < NO_CHECKS_AFTER
            || (self.no_checks_told_before && !likely)
        {
            return;
        }
        self.no_checks_told = true;
        self.no_checks_told_before = true;
        events.push(WatchEvent::NoChecks {
            minutes: waited.num_minutes(),
            expected,
            url: url.to_owned(),
        });
    }

    /// The branch must be brought up to date. A conflict is reported as one,
    /// and once it is solved the branch may still be behind.
    fn outdated(&mut self, next: &PrSnapshot, url: &str, events: &mut Vec<WatchEvent>) {
        if next.mergeable == ForgeMergeable::Conflicting {
            self.behind = false;
            return;
        }
        let Some(behind) = next.signals.rebase_required else {
            return;
        };
        if behind && !self.behind {
            events.push(WatchEvent::NeedsRebase {
                base: next.summary.base_branch.clone(),
                url: url.to_owned(),
            });
        }
        self.behind = behind;
    }

    /// The merge queue dropped the PR.
    fn queue(&mut self, next: &PrSnapshot, url: &str, events: &mut Vec<WatchEvent>) {
        let Some(history) = &next.signals.merge_queue else {
            return;
        };
        let Some(removal) = &history.last_removal else {
            self.removal.get_or_insert(None);
            return;
        };
        let news = match &self.removal {
            Some(known) => known.as_deref() != Some(removal.id.as_str()),
            // The baseline could not read the queue. Only then does the time
            // decide, with a second of room for forges that round it.
            None => self
                .since
                .is_some_and(|since| removal.removed_at >= since - TimeDelta::seconds(1)),
        };
        if news {
            events.push(WatchEvent::LeftMergeQueue {
                reason: removal.reason.clone(),
                url: url.to_owned(),
            });
        }
        self.removal = Some(Some(removal.id.clone()));
    }

    /// Comments and reviews, new or edited.
    ///
    /// They are known by id, author and time: Azure DevOps numbers comments
    /// from one in every thread, and two that shared a key would look like one
    /// comment being edited back and forth. Only someone other than the account wakes the agent. An
    /// account with no known login cannot make that distinction, so the watch
    /// skips these rather than waking the agent for its own words.
    fn remarks(
        &mut self,
        next: &PrSnapshot,
        url: &str,
        viewer: Option<&str>,
        events: &mut Vec<WatchEvent>,
    ) {
        let someone_else = |author: &str| viewer.is_some_and(|viewer| !same_login(author, viewer));
        let mut listed = HashMap::new();
        let general = next.comments.comments.iter().map(|comment| {
            (
                &comment.comment_id,
                &comment.author,
                &comment.body,
                &comment.web_url,
                comment.created_at,
                true,
            )
        });
        let inline = next
            .comments
            .threads
            .iter()
            .flat_map(|thread| &thread.comments)
            .map(|comment| {
                (
                    &comment.comment_id,
                    &comment.author,
                    &comment.body,
                    &comment.web_url,
                    comment.created_at,
                    false,
                )
            });
        for (id, author, body, web_url, created_at, general) in general.chain(inline) {
            let key = numbered(
                &mut listed,
                format!("{id}:{}:{}", bare_login(author), created_at.timestamp()),
            );
            let known = self.comments.get(&key);
            let failures = pre_merge_failures(author, body);
            let failures_known =
                failures.is_none() || known.is_some_and(|known| known.failures == failures);
            if general && failures_known && is_progress_only(author, body) {
                // Left out of the memory, so the result that replaces it is
                // compared with what the agent last saw.
                continue;
            }
            let text = meaningful_text(body);
            let edited_from = match known {
                None => None,
                Some(known) if known.text == text => continue,
                Some(known) => Some(known.text.clone()),
            };
            self.comments.insert(
                key,
                KnownText {
                    text: text.clone(),
                    failures,
                },
            );
            if !someone_else(author) {
                continue;
            }
            let url = web_url.clone().unwrap_or_else(|| url.to_owned());
            match edited_from {
                None => events.push(WatchEvent::Comment {
                    author: author.clone(),
                    excerpt: excerpt(body),
                    url,
                }),
                // A body that was emptied asks for nothing.
                Some(_) if text.is_empty() || (general && rewrites_status(author)) => {}
                Some(before) => events.push(WatchEvent::CommentEdited {
                    author: author.clone(),
                    excerpt: edit_excerpt(&before, &text),
                    url,
                }),
            }
        }

        for review in &next.comments.reviews {
            let text = meaningful_text(review.body.as_deref().unwrap_or_default());
            let before = self
                .reviews
                .insert(numbered(&mut listed, review_key(review)), text.clone());
            if !someone_else(&review.author) {
                continue;
            }
            match before {
                None => events.push(WatchEvent::Review {
                    author: review.author.clone(),
                    state: review.state,
                    url: url.to_owned(),
                }),
                Some(before) if before != text && !text.is_empty() => {
                    events.push(WatchEvent::ReviewEdited {
                        author: review.author.clone(),
                        excerpt: edit_excerpt(&before, &text),
                        url: url.to_owned(),
                    });
                }
                Some(_) => {}
            }
        }
    }
}

/// `key`, or `key#2` and so on when this read already had it.
fn numbered(listed: &mut HashMap<String, usize>, key: String) -> String {
    let count = listed.entry(key.clone()).or_default();
    *count += 1;
    if *count == 1 {
        key
    } else {
        format!("{key}#{count}")
    }
}

/// Everything in a read that waits for a person, each once.
fn holds(next: &PrSnapshot) -> Vec<Hold> {
    let github = next.summary.repo.forge == ForgeKind::GitHub;
    let approvals = next.signals.approvals.as_deref();
    let mut holds: Vec<Hold> = approvals
        .into_iter()
        .flatten()
        .map(|approval| {
            let (key, name) = match &approval.environment {
                Some(environment) => (
                    format!("run:{}/{environment}", approval.run_id),
                    format!("{} (deployment to {environment})", approval.name),
                ),
                None => (format!("run:{}", approval.run_id), approval.name.clone()),
            };
            Hold {
                key,
                label: labelled(name, approval.url.as_deref()),
            }
        })
        .collect();
    for check in &next.checks.checks {
        if check.status != ForgeCheckStatus::ActionRequired {
            continue;
        }
        let link = check.details_url.as_deref();
        let key = match link.filter(|_| github).and_then(actions_run) {
            // The run list is the better answer: it knows the environment,
            // and that a run waits only for a timer.
            Some(_) if approvals.is_some() => continue,
            Some(run) => format!("run:{run}"),
            None => format!("check:{}|{}", check.name, link.unwrap_or_default()),
        };
        holds.push(Hold {
            key,
            label: labelled(check.name.clone(), link),
        });
    }
    let mut seen = HashSet::new();
    holds.retain(|hold| seen.insert(hold.key.clone()));
    holds
}

fn labelled(name: String, url: Option<&str>) -> String {
    match url {
        Some(url) if !url.is_empty() => format!("{name} {url}"),
        _ => name,
    }
}

/// The workflow run in a GitHub Actions job URL.
fn actions_run(url: &str) -> Option<&str> {
    let (_, run) = url.split_once("/actions/runs/")?;
    let end = run.find(|c: char| !c.is_ascii_digit()).unwrap_or(run.len());
    (end > 0).then(|| &run[..end])
}

/// Whether two keys name the same hold. A run whose environment one of the
/// reads could not tell stands for all of that run.
fn same_hold(told: &str, now: &str) -> bool {
    let covers = |whole: &str, part: &str| {
        whole.starts_with("run:")
            && part
                .strip_prefix(whole)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    told == now || covers(told, now) || covers(now, told)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_is_the_same_with_or_without_its_environment() {
        assert!(same_hold("run:5", "run:5/production"));
        assert!(same_hold("run:5/production", "run:5"));
        assert!(!same_hold("run:5/staging", "run:5/production"));
        assert!(!same_hold("run:5", "run:55"));
        assert!(!same_hold("check:deploy", "check:deploy/prod"));
    }

    #[test]
    fn a_job_url_names_its_run() {
        assert_eq!(
            actions_run("https://github.com/o/r/actions/runs/123/job/4"),
            Some("123")
        );
        assert_eq!(
            actions_run("https://github.com/o/r/actions/runs/123"),
            Some("123")
        );
        assert_eq!(actions_run("https://ci.example.com/builds/7"), None);
        assert_eq!(actions_run("https://github.com/o/r/actions/runs/x"), None);
    }
}
