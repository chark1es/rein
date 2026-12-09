//! What a thread waits on after its turn ended (ADR-078).
//!
//! A thread whose turn ended can still have work in flight that will wake it:
//! a watched pull request, a subagent child, a background task the harness
//! runs, a wake-up. ADR-056 already parks such a thread in Working through
//! `ThreadState::background_work`; this module names *what* holds it, so a
//! client can say "Waiting on CI for #42" instead of "Done", and adds the
//! sources ADR-056 did not have:
//!
//! - the harness's own background work (Claude Code's background agents,
//!   commands, Monitors and `ScheduleWakeup`), reported on the session's
//!   event stream and valid only for the session generation that reported it;
//! - tasks the agent marked with the `background_wait` tool. A background
//!   command or Monitor holds the thread only once it is marked, because the
//!   same tools also run dev servers and watchers that never finish;
//! - one-shot wake-ups rein's scheduler will deliver into the thread.
//!
//! Every wait ends by itself: a marked task when the harness reports it gone,
//! its deadline passes or the session ends; a harness wake-up shortly after
//! it was due; a scheduled wake-up when it runs or is deleted. A thread can
//! therefore never stay Waiting forever.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use rein_harness::NativeBackgroundTask;
use rein_protocol::{ScheduleTaskId, ThreadWait, WaitTaskKind};

/// How long a marked wait lasts when the agent names no deadline.
pub const DEFAULT_WAIT: Duration = Duration::hours(1);
/// The longest deadline an agent may set on a marked wait.
pub const MAX_WAIT: Duration = Duration::hours(24);
/// The most tasks one thread may mark at once.
pub const MAX_MARKED: usize = 20;
/// How long a harness wake-up holds the thread after it was due. Claude Code
/// fires a wake-up up to a minute early and never late by much; past this the
/// wake-up was lost (the process was replaced) and the hold must end.
const WAKEUP_GRACE: Duration = Duration::minutes(2);
/// How long a scheduled wake-up holds the thread after it was due. The
/// scheduler runs it within moments; one still listed well after that was
/// lost (a crash between admission and the run), and must not keep the
/// thread waiting on a time in the past.
const SCHEDULED_WAKEUP_GRACE: Duration = Duration::minutes(5);

/// The harness's own background work, as one session generation reported it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct NativeWork {
    generation: u64,
    tasks: Vec<NativeBackgroundTask>,
    wakeup_at: Option<DateTime<Utc>>,
}

/// A task the agent marked with `background_wait`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Marked {
    label: Option<String>,
    until: DateTime<Utc>,
    /// The harness reported this task, so it ends when the harness says so.
    /// Otherwise rein cannot see it and only the deadline or an explicit
    /// clear ends it.
    native: bool,
}

/// How one `background_wait` call went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MarkOutcome {
    /// Task ids that were marked or cleared.
    pub matched: Vec<String>,
    /// Task ids the harness does not report, when it reports its tasks.
    pub unmatched: Vec<String>,
}

/// One thread's wait facts. Live, not journaled: a daemon restart starts every
/// harness session again, which ends the work these facts describe.
#[derive(Clone, Debug, Default)]
pub struct ThreadWaits {
    native: Option<NativeWork>,
    marked: BTreeMap<String, Marked>,
    /// The waits last worked out, published in the thread summary.
    current: Vec<ThreadWait>,
}

impl ThreadWaits {
    /// Replaces the harness's own background work for `generation`.
    ///
    /// A marked task the harness no longer lists has finished: its mark ends.
    pub fn set_native(
        &mut self,
        generation: u64,
        tasks: Vec<NativeBackgroundTask>,
        wakeup_at: Option<DateTime<Utc>>,
    ) {
        for (task_id, marked) in &mut self.marked {
            // A name the agent marked before the harness reported a task by
            // it is that task's mark from now on: listed once, with the task,
            // and ended when the harness reports it gone.
            if tasks.iter().any(|task| &task.task_id == task_id) {
                marked.native = true;
            }
        }
        self.marked.retain(|task_id, marked| {
            !marked.native || tasks.iter().any(|task| &task.task_id == task_id)
        });
        self.native = Some(NativeWork {
            generation,
            tasks,
            wakeup_at,
        });
    }

    /// Whether the harness session `generation` reports background work.
    pub fn reports_tasks(&self, generation: Option<u64>) -> bool {
        self.native
            .as_ref()
            .is_some_and(|native| Some(native.generation) == generation)
    }

    /// Whether anything here still needs the harness session `generation`
    /// alive: background work or a wake-up it reported, or a task the agent
    /// marked. The idle reaper (ADR-123) leaves such a session running.
    pub fn holds_session(&self, generation: u64) -> bool {
        !self.marked.is_empty()
            || self.native.as_ref().is_some_and(|native| {
                native.generation == generation
                    && (!native.tasks.is_empty() || native.wakeup_at.is_some())
            })
    }

    /// Marks or clears tasks the agent waits on.
    ///
    /// A task the harness reports is marked as its own: the mark ends when the
    /// harness reports it gone. Anything else is work rein cannot see (a
    /// deploy, a CI run elsewhere), taken on the agent's word and ended at
    /// `until` or when cleared. `reports` is whether this harness reports its
    /// background tasks (Claude Code does): there, an id it does not report is
    /// accepted only with a label, so a mistyped task id is refused instead of
    /// holding the thread for an hour.
    pub fn mark(
        &mut self,
        task_ids: &[String],
        waiting: bool,
        label: Option<String>,
        until: DateTime<Utc>,
        live_generation: Option<u64>,
        reports: bool,
    ) -> MarkOutcome {
        let mut outcome = MarkOutcome::default();
        let known: Vec<&NativeBackgroundTask> = self
            .native
            .as_ref()
            .filter(|native| Some(native.generation) == live_generation)
            .map(|native| native.tasks.iter().collect())
            .unwrap_or_default();
        for task_id in task_ids {
            if !waiting {
                if self.marked.remove(task_id).is_some() {
                    outcome.matched.push(task_id.clone());
                } else {
                    outcome.unmatched.push(task_id.clone());
                }
                continue;
            }
            let native = known.iter().any(|task| &task.task_id == task_id);
            if reports && !native && label.is_none() {
                outcome.unmatched.push(task_id.clone());
                continue;
            }
            if !self.marked.contains_key(task_id) && self.marked.len() >= MAX_MARKED {
                outcome.unmatched.push(task_id.clone());
                continue;
            }
            self.marked.insert(
                task_id.clone(),
                Marked {
                    label: label.clone(),
                    until,
                    native,
                },
            );
            outcome.matched.push(task_id.clone());
        }
        outcome
    }

    /// Ends the waits a person's Stop can end: every mark, and the hold of
    /// the harness's own work and wake-up (the harness keeps running them; a
    /// later change it reports holds the thread again). Returns whether
    /// anything was released. Scheduled wake-ups and subagents are not marks:
    /// they end when deleted or stopped.
    pub fn release(&mut self) -> bool {
        let held = !self.marked.is_empty()
            || self
                .native
                .as_ref()
                .is_some_and(|native| !native.tasks.is_empty() || native.wakeup_at.is_some());
        self.marked.clear();
        self.native = None;
        held
    }

    /// Works out the thread's own waits (everything but subagent children),
    /// dropping marks and wake-ups whose time has passed.
    pub fn own_waits(
        &mut self,
        now: DateTime<Utc>,
        live_generation: Option<u64>,
        pull_requests: &[(String, u32)],
        wakeups: &[(DateTime<Utc>, ScheduleTaskId)],
    ) -> Vec<ThreadWait> {
        self.marked.retain(|_, marked| marked.until > now);
        if self
            .native
            .as_ref()
            .and_then(|native| native.wakeup_at)
            .is_some_and(|at| now > at + WAKEUP_GRACE)
            && let Some(native) = self.native.as_mut()
        {
            native.wakeup_at = None;
        }
        let mut waits: Vec<ThreadWait> = pull_requests
            .iter()
            .map(|(repository, number)| ThreadWait::PullRequest {
                repository: repository.clone(),
                number: *number,
            })
            .collect();
        let native = self
            .native
            .as_ref()
            .filter(|native| Some(native.generation) == live_generation);
        if let Some(native) = native {
            for task in &native.tasks {
                let marked = self.marked.get(&task.task_id);
                // A background agent is work the thread waits for. A command
                // or Monitor is as often a dev server, so it holds only once
                // the agent marked it (T3 Code's `awaited`).
                let holds = task.kind == WaitTaskKind::Agent || marked.is_some();
                if !holds {
                    continue;
                }
                waits.push(ThreadWait::Task {
                    task_id: task.task_id.clone(),
                    task: task.kind,
                    label: marked
                        .and_then(|marked| marked.label.clone())
                        .or_else(|| task.label.clone()),
                    until: marked.map(|marked| marked.until),
                });
            }
            if let Some(at) = native.wakeup_at {
                waits.push(ThreadWait::Wakeup {
                    at,
                    scheduled_task_id: None,
                });
            }
        }
        for (task_id, marked) in &self.marked {
            if marked.native {
                // A native mark is listed with its task above, and only while
                // its session lives.
                continue;
            }
            waits.push(ThreadWait::Task {
                task_id: task_id.clone(),
                task: WaitTaskKind::Other,
                label: marked.label.clone(),
                until: Some(marked.until),
            });
        }
        for (at, task_id) in wakeups {
            if now > *at + SCHEDULED_WAKEUP_GRACE {
                continue;
            }
            waits.push(ThreadWait::Wakeup {
                at: *at,
                scheduled_task_id: Some(task_id.clone()),
            });
        }
        waits
    }

    /// Stores the waits the summary publishes; returns whether they changed.
    pub fn publish(&mut self, waits: Vec<ThreadWait>) -> bool {
        if self.current == waits {
            return false;
        }
        self.current = waits;
        true
    }

    /// The waits the summary publishes.
    pub fn current(&self) -> &[ThreadWait] {
        &self.current
    }
}

/// The deadline for a mark: `minutes` from now, or the default, capped.
pub fn mark_deadline(now: DateTime<Utc>, minutes: Option<u64>) -> DateTime<Utc> {
    let wanted = minutes
        .and_then(|minutes| i64::try_from(minutes).ok())
        .map(Duration::minutes)
        .unwrap_or(DEFAULT_WAIT);
    now + wanted.clamp(Duration::minutes(1), MAX_WAIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, kind: WaitTaskKind) -> NativeBackgroundTask {
        NativeBackgroundTask {
            task_id: id.into(),
            kind,
            label: Some(format!("{id} label")),
        }
    }

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_800_000_000, 0).expect("time")
            + Duration::minutes(minutes)
    }

    #[test]
    fn a_background_agent_holds_but_a_command_holds_only_once_marked() {
        let mut waits = ThreadWaits::default();
        waits.set_native(
            1,
            vec![
                task("a", WaitTaskKind::Agent),
                task("b", WaitTaskKind::Command),
            ],
            None,
        );
        let own = waits.own_waits(at(0), Some(1), &[], &[]);
        assert_eq!(own.len(), 1, "only the agent holds: {own:?}");

        let outcome = waits.mark(&["b".into()], true, None, at(30), Some(1), true);
        assert_eq!(outcome.matched, vec!["b".to_string()]);
        let own = waits.own_waits(at(0), Some(1), &[], &[]);
        assert_eq!(own.len(), 2, "the marked command holds too: {own:?}");
    }

    #[test]
    fn a_harness_that_reports_tasks_refuses_an_unknown_id_without_a_label() {
        let mut waits = ThreadWaits::default();
        waits.set_native(1, vec![task("b", WaitTaskKind::Command)], None);
        let outcome = waits.mark(&["nope".into()], true, None, at(30), Some(1), true);
        assert_eq!(outcome.unmatched, vec!["nope".to_string()]);
        assert!(waits.own_waits(at(0), Some(1), &[], &[]).is_empty());
    }

    #[test]
    fn work_rein_cannot_see_is_marked_with_a_label_on_any_harness() {
        let mut waits = ThreadWaits::default();
        waits.set_native(1, Vec::new(), None);
        let outcome = waits.mark(
            &["deploy".into()],
            true,
            Some("production deploy".into()),
            at(30),
            Some(1),
            true,
        );
        assert_eq!(outcome.matched, vec!["deploy".to_string()]);
        let own = waits.own_waits(at(0), Some(1), &[], &[]);
        assert_eq!(
            own,
            vec![ThreadWait::Task {
                task_id: "deploy".into(),
                task: WaitTaskKind::Other,
                label: Some("production deploy".into()),
                until: Some(at(30)),
            }]
        );
        // It is not the harness's, so a roster change does not end it, and a
        // replaced session does not either; its deadline does.
        waits.set_native(2, Vec::new(), None);
        assert_eq!(waits.own_waits(at(0), Some(2), &[], &[]).len(), 1);
        assert!(waits.own_waits(at(31), Some(2), &[], &[]).is_empty());
    }

    #[test]
    fn a_finished_task_ends_its_mark() {
        let mut waits = ThreadWaits::default();
        waits.set_native(1, vec![task("b", WaitTaskKind::Command)], None);
        waits.mark(&["b".into()], true, None, at(30), Some(1), true);
        waits.set_native(1, Vec::new(), None);
        assert!(waits.own_waits(at(0), Some(1), &[], &[]).is_empty());
        // Re-listing the same id later does not bring the old mark back.
        waits.set_native(1, vec![task("b", WaitTaskKind::Command)], None);
        assert!(waits.own_waits(at(0), Some(1), &[], &[]).is_empty());
    }

    #[test]
    fn marks_and_wakeups_expire() {
        let mut waits = ThreadWaits::default();
        waits.mark(
            &["x".into()],
            true,
            Some("deploy".into()),
            at(10),
            None,
            false,
        );
        waits.set_native(1, Vec::new(), Some(at(5)));
        assert_eq!(waits.own_waits(at(0), Some(1), &[], &[]).len(), 2);
        // The wake-up holds through its grace, the mark until its deadline.
        assert_eq!(waits.own_waits(at(6), Some(1), &[], &[]).len(), 2);
        assert_eq!(waits.own_waits(at(8), Some(1), &[], &[]).len(), 1);
        assert!(waits.own_waits(at(11), Some(1), &[], &[]).is_empty());
    }

    #[test]
    fn a_replaced_session_holds_nothing() {
        let mut waits = ThreadWaits::default();
        waits.set_native(1, vec![task("a", WaitTaskKind::Agent)], Some(at(5)));
        assert!(waits.own_waits(at(0), Some(2), &[], &[]).is_empty());
        waits.set_native(1, vec![task("a", WaitTaskKind::Agent)], None);
        waits.mark(&["a".into()], true, None, at(30), Some(1), true);
        waits.mark(&["other".into()], true, None, at(30), Some(1), false);
        // The session was replaced: its own work and the mark on it hold
        // nothing, the unseen mark still does.
        let own = waits.own_waits(at(0), Some(2), &[], &[]);
        assert_eq!(own.len(), 1, "only the unseen mark is left: {own:?}");
        assert!(waits.release(), "a Stop releases the rest");
        assert!(waits.own_waits(at(0), Some(1), &[], &[]).is_empty());
        assert!(!waits.release(), "nothing left to release");
    }

    #[test]
    fn clearing_a_mark_ends_it() {
        let mut waits = ThreadWaits::default();
        waits.mark(&["x".into()], true, None, at(10), None, false);
        let outcome = waits.mark(&["x".into(), "y".into()], false, None, at(10), None, false);
        assert_eq!(outcome.matched, vec!["x".to_string()]);
        assert_eq!(outcome.unmatched, vec!["y".to_string()]);
        assert!(waits.own_waits(at(0), None, &[], &[]).is_empty());
    }

    #[test]
    fn pull_requests_and_scheduled_wakeups_are_listed() {
        let mut waits = ThreadWaits::default();
        let id = ScheduleTaskId::new_uuid_v7();
        let own = waits.own_waits(at(0), None, &[("o/r".into(), 7)], &[(at(30), id.clone())]);
        assert_eq!(
            own,
            vec![
                ThreadWait::PullRequest {
                    repository: "o/r".into(),
                    number: 7
                },
                ThreadWait::Wakeup {
                    at: at(30),
                    scheduled_task_id: Some(id)
                },
            ]
        );
    }

    #[test]
    fn deadlines_are_clamped() {
        assert_eq!(mark_deadline(at(0), None), at(60));
        assert_eq!(mark_deadline(at(0), Some(0)), at(1));
        assert_eq!(mark_deadline(at(0), Some(100_000)), at(0) + MAX_WAIT);
    }

    #[test]
    fn a_marked_name_the_harness_later_reports_is_listed_once() {
        let mut waits = ThreadWaits::default();
        waits.set_native(1, Vec::new(), None);
        waits.mark(
            &["b9".into()],
            true,
            Some("the build".into()),
            at(30),
            Some(1),
            true,
        );
        waits.set_native(1, vec![task("b9", WaitTaskKind::Command)], None);
        let own = waits.own_waits(at(0), Some(1), &[], &[]);
        assert_eq!(own.len(), 1, "one wait, not two: {own:?}");
        assert!(matches!(
            &own[0],
            ThreadWait::Task { task: WaitTaskKind::Command, label: Some(label), .. } if label == "the build"
        ));
        // It is the harness's task now: it ends when the harness says so.
        waits.set_native(1, Vec::new(), None);
        assert!(waits.own_waits(at(0), Some(1), &[], &[]).is_empty());
    }

    #[test]
    fn a_scheduled_wakeup_long_past_due_holds_nothing() {
        let mut waits = ThreadWaits::default();
        let id = ScheduleTaskId::new_uuid_v7();
        let due = at(10);
        assert_eq!(
            waits
                .own_waits(at(12), None, &[], &[(due, id.clone())])
                .len(),
            1
        );
        assert!(
            waits.own_waits(at(16), None, &[], &[(due, id)]).is_empty(),
            "a wake-up the scheduler lost does not keep the thread waiting"
        );
    }
}
