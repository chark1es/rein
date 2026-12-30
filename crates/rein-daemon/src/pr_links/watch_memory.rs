//! What one watcher already knows beyond its last snapshot.
//!
//! Most changes show as a difference between two reads. The ones here do not:
//! "nothing has reported for a quarter of an hour" needs a clock, an approval
//! that waits must not be told on every read, and a comment a truncated read
//! left out is not new when it comes back.
//!
//! The memory lives inside the watcher's baseline snapshot, so an undelivered
//! wake that puts the old baseline back puts the memory back with it, and news
//! that waits for a busy thread is stored with it across a restart.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, TimeDelta, Utc};
use rein_forge::quote_for_agent;
use rein_protocol::{ForgeCheckStatus, ForgeKind, ForgeMergeable};
use serde::{Deserialize, Serialize};

use super::remark::{
    bare_login, edit_excerpt, excerpt, is_bot, is_progress_only, is_typo_fix, meaningful_text,
    pre_merge_failures, rewrites_status,
};
use super::{PrSnapshot, WatchEvent, has_reported_checks, is_over, review_key, same_login};

/// How long a head commit may go without any check before the agent is told.
pub(super) const NO_CHECKS_AFTER: TimeDelta = TimeDelta::minutes(15);

/// See the module documentation.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct WatchMemory {
    /// When this watcher took its baseline. `None` while it is taken, and in a
    /// baseline stored before there was a memory.
    since: Option<DateTime<Utc>>,
    /// When a read first found the current head without any check.
    no_checks_since: Option<DateTime<Utc>>,
    /// The agent was told that the current head has no checks.
    no_checks_told: bool,
    /// The agent was told that about any head.
    no_checks_told_before: bool,
    /// Some head reported a check while this watch ran.
    checks_seen: bool,
    /// Approvals of the current head the agent was told about.
    holds: BTreeSet<String>,
    /// The agent knows the branch is behind its base.
    behind_base: Option<String>,
    /// A read could say what the merge queue last did.
    queue_read: bool,
    /// The newest merge queue removal such a read saw.
    removal: Option<String>,
    comments: HashMap<String, KnownText>,
    reviews: HashMap<String, String>,
    #[serde(default)]
    awaiting_activity: bool,
}

/// The last version of a comment that was more than a progress notice.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct KnownText {
    text: String,
    failures: Option<String>,
}

/// One thing that waits for a person, and what tells it apart from others.
pub(super) struct Hold {
    pub(super) key: String,
    /// Its name in quotes, since a pull request can choose it, and its link.
    pub(super) label: String,
}

impl WatchMemory {
    /// The small set of notices that can fire without a transition.
    /// Comments and reviews take a fresh baseline on an ordinary restart.
    pub(super) fn reminders(&self) -> Self {
        Self {
            holds: self.holds.clone(),
            behind_base: self.behind_base.clone(),
            no_checks_told: self.no_checks_told,
            no_checks_told_before: self.no_checks_told_before,
            ..Self::default()
        }
    }

    pub(super) fn restore_reminders(&mut self, saved: Self) {
        self.holds = saved.holds;
        self.behind_base = saved.behind_base;
        self.no_checks_told = saved.no_checks_told;
        self.no_checks_told_before = saved.no_checks_told_before;
    }

    /// The memory a new watcher starts with: everything in `snapshot` is old
    /// news. Unless the answer to the watch request told it to the agent
    /// (`told`), that leaves out an outstanding approval and a required base
    /// update: either can wait for ever without changing.
    pub(super) fn start(snapshot: &PrSnapshot, told: bool, now: DateTime<Utc>) -> Self {
        let mut memory = Self::default();
        // Without a viewer the texts are still recorded; the events are old
        // news either way.
        memory.advance(snapshot, "", false, None, now);
        if !told {
            memory.holds.clear();
            memory.behind_base = None;
        }
        memory.awaiting_activity = snapshot.comments.is_none();
        memory.since = Some(now);
        memory
    }

    /// Whether this is no watcher's memory yet.
    pub(super) fn is_unset(&self) -> bool {
        self.since.is_none()
    }

    /// The agent read the answer to a watch request, which says what in `next`
    /// waits for a person, whether anything reported and whether the branch is
    /// behind. It does not say what people wrote or what the queue did.
    pub(super) fn answered(&mut self, next: &PrSnapshot, new_head: bool, now: DateTime<Utc>) {
        self.state(next, "", new_head, now);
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
        let mut events = self.state(next, url, new_head, now);
        self.queue(next, url, &mut events);
        if is_over(next) {
            // The end of the PR is the news; none of this can be acted on.
            events.clear();
        }
        self.remarks(next, url, viewer, &mut events);
        events
    }

    /// What the head commit waits for.
    fn state(
        &mut self,
        next: &PrSnapshot,
        url: &str,
        new_head: bool,
        now: DateTime<Utc>,
    ) -> Vec<WatchEvent> {
        if new_head {
            self.no_checks_since = None;
            self.no_checks_told = false;
            self.holds.clear();
            self.behind_base = None;
        }
        let mut events = Vec::new();
        let waiting = self.approvals(next, url, &mut events);
        self.missing_checks(next, url, waiting, now, &mut events);
        self.outdated(next, url, &mut events);
        events
    }

    /// Checks and runs that wait for a person. Returns whether any do.
    fn approvals(&mut self, next: &PrSnapshot, url: &str, events: &mut Vec<WatchEvent>) -> bool {
        let holds = holds(next);
        let waiting = !holds.is_empty();
        for hold in &holds {
            if !self.holds.iter().any(|told| same_hold(told, &hold.key)) {
                events.push(WatchEvent::AwaitingApproval {
                    key: hold.key.clone(),
                    label: hold.label.clone(),
                    with_pass: false,
                    url: url.to_owned(),
                });
            }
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
            .map(|check| quote_for_agent(&check.name))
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

    /// A queued instruction for this branch expired before delivery.
    pub(super) fn retire_rebase(&mut self, base: &str) {
        if self.behind_base.as_deref() == Some(base) {
            self.behind_base = None;
        }
    }

    /// The branch must be brought up to date. A conflict is reported as one,
    /// and once it is solved the branch may still be behind.
    fn outdated(&mut self, next: &PrSnapshot, url: &str, events: &mut Vec<WatchEvent>) {
        if next.mergeable == ForgeMergeable::Conflicting {
            self.behind_base = None;
            return;
        }
        let Some(behind) = next.signals.rebase_required else {
            return;
        };
        if behind && self.behind_base.as_ref() != Some(&next.summary.base_branch) {
            events.push(WatchEvent::NeedsRebase {
                base: next.summary.base_branch.clone(),
                url: url.to_owned(),
            });
        }
        self.behind_base = behind.then(|| next.summary.base_branch.clone());
    }

    /// The merge queue dropped the PR.
    fn queue(&mut self, next: &PrSnapshot, url: &str, events: &mut Vec<WatchEvent>) {
        let Some(history) = &next.signals.merge_queue else {
            return;
        };
        let first_read = !std::mem::replace(&mut self.queue_read, true);
        let Some(removal) = &history.last_removal else {
            return;
        };
        let news = if first_read {
            // The baseline could not read the queue. Only then does the time
            // decide, with a second of room for forges that round it.
            self.since
                .is_some_and(|since| removal.removed_at >= since - TimeDelta::seconds(1))
        } else {
            self.removal.as_deref() != Some(removal.id.as_str())
        };
        if news {
            events.push(WatchEvent::LeftMergeQueue {
                reason: removal.reason.clone(),
                url: url.to_owned(),
            });
        }
        self.removal = Some(removal.id.clone());
    }

    /// Comments and reviews, new or edited.
    ///
    /// They are known by id, author and time: Azure DevOps numbers comments
    /// from one in every thread, and two that shared a key would look like one
    /// comment being edited back and forth. Only someone other than the
    /// account wakes the agent. An account with no known login cannot make that
    /// distinction, so the watch skips these rather than waking the agent for
    /// its own words.
    fn remarks(
        &mut self,
        next: &PrSnapshot,
        url: &str,
        viewer: Option<&str>,
        events: &mut Vec<WatchEvent>,
    ) {
        let Some(page) = &next.comments else {
            return;
        };
        // A first successful page after an unread baseline is history.
        let viewer = if std::mem::take(&mut self.awaiting_activity) {
            None
        } else {
            viewer
        };
        let someone_else = |author: &str| viewer.is_some_and(|viewer| !same_login(author, viewer));
        let mut listed = HashMap::new();
        let general = page.comments.iter().map(|comment| {
            (
                &comment.comment_id,
                &comment.author,
                &comment.body,
                &comment.web_url,
                comment.created_at,
                true,
            )
        });
        let inline = page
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
                    edited: false,
                    url,
                }),
                Some(_) if general && rewrites_status(author) => {}
                Some(before) if asks_nothing_new(author, &before, &text) => {}
                Some(before) => events.push(WatchEvent::Comment {
                    author: author.clone(),
                    excerpt: edit_excerpt(&before, &text),
                    edited: true,
                    url,
                }),
            }
        }

        for review in &page.reviews {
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
                Some(before)
                    if before != text && !asks_nothing_new(&review.author, &before, &text) =>
                {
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

/// Whether an edit is no news: a body that was emptied, or a person's typo
/// fixed. A bot edits to report, so any change of its words counts.
fn asks_nothing_new(author: &str, before: &str, after: &str) -> bool {
    after.is_empty() || (!is_bot(author) && is_typo_fix(before, after))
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

/// What in a read waits for a person, in words: each name in quotes, with a
/// link where there is one.
pub(super) fn waiting_for_approval(next: &PrSnapshot) -> Vec<String> {
    holds(next).into_iter().map(|hold| hold.label).collect()
}

/// Everything in a read that waits for a person, each once.
pub(super) fn holds(next: &PrSnapshot) -> Vec<Hold> {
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
                label: labelled(&name, approval.url.as_deref()),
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
            label: labelled(&check.name, link),
        });
    }
    let mut seen = HashSet::new();
    holds.retain(|hold| seen.insert(hold.key.clone()));
    holds
}

fn labelled(name: &str, url: Option<&str>) -> String {
    let name = quote_for_agent(name);
    match url {
        Some(url) if !url.is_empty() => format!("{name} {url}"),
        _ => name,
    }
}

/// The workflow run in a GitHub Actions job URL.
pub(super) fn actions_run(url: &str) -> Option<&str> {
    let (_, run) = url.split_once("/actions/runs/")?;
    let end = run.find(|c: char| !c.is_ascii_digit()).unwrap_or(run.len());
    (end > 0).then(|| &run[..end])
}

/// Whether two keys name the same hold. A run whose environment one of the
/// reads could not tell stands for all of that run.
pub(super) fn same_hold(told: &str, now: &str) -> bool {
    let covers = |whole: &str, part: &str| {
        whole.starts_with("run:")
            && !whole.contains('/')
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
        assert!(!same_hold("run:5/prod", "run:5/prod/eu"));
        assert!(!same_hold("run:5/prod/eu", "run:5/prod"));
        assert!(same_hold("run:5", "run:5/prod/eu"));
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
