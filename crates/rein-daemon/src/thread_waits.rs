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
//!
//! Scheduled jobs the harness keeps in its process (Claude Code's
//! `CronCreate` and `/loop`, ADR-228) are not waits: the thread is not
//! Waiting on them. They only keep the session alive, so the idle reaper and
//! a settle do not end it, for at most [`CRON_HOLD_CEILING`].

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use rein_harness::{NativeBackgroundTask, NativeCron};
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
/// The longest the harness's scheduled jobs keep an idle session alive,
/// counted from the newest job (ADR-228), so a job the tracker over-holds (a
/// recurring job the CLI already expired) cannot pin a Claude process and its
/// memory for days (ADR-123). It bounds only the hold: a loop that fires more
/// often than the idle timeout keeps the session through its own turns, and
/// for that one Claude's own expiry of recurring jobs is the bound.
pub const CRON_HOLD_CEILING: Duration = Duration::hours(24);

/// The harness's own background work, as one session generation reported it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct NativeWork {
    generation: u64,
    tasks: Vec<NativeBackgroundTask>,
    wakeup_at: Option<DateTime<Utc>>,
    /// Scheduled jobs the process keeps (ADR-228).
    crons: Vec<NativeCron>,
    /// When the newest of `crons` was first reported.
    crons_since: Option<DateTime<Utc>>,
    /// The cron hold passed [`CRON_HOLD_CEILING`]: the jobs no longer keep
    /// the session alive.
    crons_expired: bool,
    /// A Stop ended the hold of the tasks and the wake-up. The harness keeps
    /// running them, so they stay listed for [`ThreadWaits::still_runs`].
    released: bool,
}

impl NativeWork {
    /// Whether tasks of any kind, or a wake-up, still hold the session.
    fn holds(&self) -> bool {
        !self.released && (!self.tasks.is_empty() || self.wakeup_at.is_some())
    }

    /// The wake-up the thread waits on.
    fn held_wakeup(&self) -> Option<DateTime<Utc>> {
        self.wakeup_at.filter(|_| !self.released)
    }

    /// Whether the thread waits on `task`. A background agent is work it
    /// waits for. A command or Monitor is as often a dev server, so it holds
    /// only once the agent marked it (T3 Code's `awaited`).
    fn awaits(&self, task: &NativeBackgroundTask, marked: &BTreeMap<String, Marked>) -> bool {
        marked.contains_key(&task.task_id) || (!self.released && task.kind == WaitTaskKind::Agent)
    }

    /// Whether the scheduled jobs still keep the session alive.
    fn crons_hold(&self) -> bool {
        !self.crons.is_empty() && !self.crons_expired
    }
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
    /// Marks a Stop released whose work only the agent's word tells of, with
    /// their deadlines: that work may go on all the same.
    released: BTreeMap<String, DateTime<Utc>>,
    /// The waits last worked out, published in the thread summary.
    current: Vec<ThreadWait>,
}

impl ThreadWaits {
    /// Replaces the harness's own background work for `generation`.
    ///
    /// A marked task the harness no longer lists has finished: its mark ends.
    /// A scheduled job not seen before starts the cron hold's ceiling again.
    pub fn set_native(
        &mut self,
        generation: u64,
        tasks: Vec<NativeBackgroundTask>,
        wakeup_at: Option<DateTime<Utc>>,
        crons: Vec<NativeCron>,
        now: DateTime<Utc>,
    ) {
        for (task_id, marked) in &mut self.marked {
            // A name the agent marked before the harness reported a task by
            // it is that task's mark from now on: listed once, with the task,
            // and ended when the harness reports it gone.
            if tasks.iter().any(|task| &task.task_id == task_id) {
                marked.native = true;
            }
        }
        // Seen by the harness from now on, which says when it ends.
        self.released
            .retain(|task_id, _| !tasks.iter().any(|task| &task.task_id == task_id));
        self.marked.retain(|task_id, marked| {
            !marked.native || tasks.iter().any(|task| &task.task_id == task_id)
        });
        let known = self
            .native
            .as_ref()
            .filter(|native| native.generation == generation);
        let (crons_since, crons_expired) = if crons.is_empty() {
            (None, false)
        } else if crons.iter().all(|cron| {
            known.is_some_and(|native| native.crons.iter().any(|seen| seen.job_id == cron.job_id))
        }) {
            known.map_or((Some(now), false), |native| {
                (native.crons_since, native.crons_expired)
            })
        } else {
            (Some(now), false)
        };
        self.native = Some(NativeWork {
            generation,
            tasks,
            wakeup_at,
            crons,
            crons_since,
            crons_expired,
            released: false,
        });
    }

    /// Whether the harness session `generation` reports background work.
    pub fn reports_tasks(&self, generation: Option<u64>) -> bool {
        self.native
            .as_ref()
            .is_some_and(|native| Some(native.generation) == generation)
    }

    /// Whether anything here still needs the harness session `generation`
    /// alive: background work or a wake-up it reported, a task the agent
    /// marked, or scheduled jobs it keeps (until [`Self::expire_crons`] finds
    /// them past [`CRON_HOLD_CEILING`]). The idle reaper (ADR-123) and a
    /// settle leave such a session running.
    pub fn holds_session(&self, generation: u64) -> bool {
        !self.marked.is_empty()
            || self.native.as_ref().is_some_and(|native| {
                native.generation == generation && (native.holds() || native.crons_hold())
            })
    }

    /// Whether work the session `generation` runs still needs it: what
    /// [`Self::holds_session`] counts except scheduled jobs. Context-full
    /// recovery asks this (ADR-228): a full context cannot run the jobs
    /// either, and the person cannot ask the agent to cancel them, so they
    /// must not block a fresh session. Ending the session says in the thread
    /// how many jobs stopped.
    pub fn holds_session_for_work(&self, generation: u64) -> bool {
        !self.marked.is_empty()
            || self
                .native
                .as_ref()
                .is_some_and(|native| native.generation == generation && native.holds())
    }

    /// Whether anything the thread started may still run or start later:
    /// every task the live session reports, waited for or not, its wake-up
    /// and scheduled jobs, and work only the agent's word tells of. A Stop
    /// changes none of it: the hold ends, the work goes on. Whoever takes the
    /// thread's folder away asks this (ADR-250).
    pub fn still_runs(&self, live_generation: Option<u64>, now: DateTime<Utc>) -> bool {
        self.native.as_ref().is_some_and(|native| {
            Some(native.generation) == live_generation
                && (!native.tasks.is_empty()
                    || native.wakeup_at.is_some_and(|at| now <= at + WAKEUP_GRACE)
                    || !native.crons.is_empty())
        }) || self
            .marked
            .values()
            .any(|marked| !marked.native && marked.until > now)
            || self.released.values().any(|until| *until > now)
    }

    /// Drops one-time jobs well past due (they fire once and are gone) and
    /// ends the cron hold once its newest job is [`CRON_HOLD_CEILING`] old.
    /// The idle reaper and a settle call it before they judge a session.
    pub fn expire_crons(&mut self, now: DateTime<Utc>) {
        let Some(native) = self.native.as_mut() else {
            return;
        };
        native.crons.retain(|cron| {
            cron.fires_at
                .is_none_or(|fires_at| now <= fires_at + WAKEUP_GRACE)
        });
        if native.crons.is_empty() {
            native.crons_since = None;
            native.crons_expired = false;
        } else if native
            .crons_since
            .is_some_and(|since| now >= since + CRON_HOLD_CEILING)
        {
            native.crons_expired = true;
        }
    }

    /// Whether the session `generation` runs work the thread is Waiting on,
    /// which ending the session would kill: a background agent, a task the
    /// agent marked, or a wake-up (ADR-228).
    ///
    /// This is exactly what the person sees as Waiting and can release with
    /// Stop. A plain background command or Monitor (as often a dev server)
    /// does not count, nor do scheduled jobs: they are not shown as waits,
    /// so nothing would tell the person what to wait for.
    pub fn runs_waited_work(&self, generation: u64) -> bool {
        self.native.as_ref().is_some_and(|native| {
            native.generation == generation
                && (native.held_wakeup().is_some()
                    || native
                        .tasks
                        .iter()
                        .any(|task| native.awaits(task, &self.marked)))
        })
    }

    /// Whether the session `generation` works right now in the background: a
    /// background agent, or a command the agent marked as waited for. A
    /// wake-up is a time, not work. Keep-awake asks this (ADR-262).
    pub fn works_in_background(&self, generation: u64) -> bool {
        self.native.as_ref().is_some_and(|native| {
            native.generation == generation
                && native
                    .tasks
                    .iter()
                    .any(|task| native.awaits(task, &self.marked))
        })
    }

    /// How many scheduled jobs the session `generation` keeps, held or not.
    pub fn crons_of(&self, generation: u64) -> usize {
        self.native
            .as_ref()
            .filter(|native| native.generation == generation)
            .map_or(0, |native| native.crons.len())
    }

    /// Whether the session `generation` keeps scheduled jobs that the cron
    /// hold no longer covers (the ceiling passed).
    pub fn crons_past_ceiling(&self, generation: u64) -> bool {
        self.native.as_ref().is_some_and(|native| {
            native.generation == generation && !native.crons.is_empty() && native.crons_expired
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
                // The agent says the work is over, whatever a Stop released.
                let released = self.released.remove(task_id).is_some();
                if self.marked.remove(task_id).is_some() || released {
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
    /// the harness's own work and wake-up. The harness keeps running them, so
    /// they stay known to [`Self::still_runs`]; a later change it reports
    /// holds the thread again. Returns whether anything was released.
    /// Scheduled wake-ups and subagents are not marks: they end when deleted
    /// or stopped. The harness's scheduled jobs are not waits either, so their
    /// session hold stays (ADR-228).
    pub fn release(&mut self) -> bool {
        let held = !self.marked.is_empty() || self.native.as_ref().is_some_and(NativeWork::holds);
        self.released.extend(
            std::mem::take(&mut self.marked)
                .into_iter()
                .filter(|(_, marked)| !marked.native)
                .map(|(task_id, marked)| (task_id, marked.until)),
        );
        if let Some(native) = self.native.as_mut() {
            native.released = true;
        }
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
        self.released.retain(|_, until| *until > now);
        if self
            .native
            .as_ref()
            .and_then(|native| native.wakeup_at)
            .is_some_and(|at| now > at + WAKEUP_GRACE)
            && let Some(native) = self.native.as_mut()
        {
            native.wakeup_at = None;
        }
        self.expire_crons(now);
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
                if !native.awaits(task, &self.marked) {
                    continue;
                }
                let marked = self.marked.get(&task.task_id);
                waits.push(ThreadWait::Task {
                    task_id: task.task_id.clone(),
                    task: task.kind,
                    label: marked
                        .and_then(|marked| marked.label.clone())
                        .or_else(|| task.label.clone()),
                    until: marked.map(|marked| marked.until),
                });
            }
            if let Some(at) = native.held_wakeup() {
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
            Vec::new(),
            at(0),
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
        waits.set_native(
            1,
            vec![task("b", WaitTaskKind::Command)],
            None,
            Vec::new(),
            at(0),
        );
        let outcome = waits.mark(&["nope".into()], true, None, at(30), Some(1), true);
        assert_eq!(outcome.unmatched, vec!["nope".to_string()]);
        assert!(waits.own_waits(at(0), Some(1), &[], &[]).is_empty());
    }

    #[test]
    fn work_rein_cannot_see_is_marked_with_a_label_on_any_harness() {
        let mut waits = ThreadWaits::default();
        waits.set_native(1, Vec::new(), None, Vec::new(), at(0));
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
        waits.set_native(2, Vec::new(), None, Vec::new(), at(0));
        assert_eq!(waits.own_waits(at(0), Some(2), &[], &[]).len(), 1);
        assert!(waits.own_waits(at(31), Some(2), &[], &[]).is_empty());
    }

    #[test]
    fn a_finished_task_ends_its_mark() {
        let mut waits = ThreadWaits::default();
        waits.set_native(
            1,
            vec![task("b", WaitTaskKind::Command)],
            None,
            Vec::new(),
            at(0),
        );
        waits.mark(&["b".into()], true, None, at(30), Some(1), true);
        waits.set_native(1, Vec::new(), None, Vec::new(), at(0));
        assert!(waits.own_waits(at(0), Some(1), &[], &[]).is_empty());
        // Re-listing the same id later does not bring the old mark back.
        waits.set_native(
            1,
            vec![task("b", WaitTaskKind::Command)],
            None,
            Vec::new(),
            at(0),
        );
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
        waits.set_native(1, Vec::new(), Some(at(5)), Vec::new(), at(0));
        assert_eq!(waits.own_waits(at(0), Some(1), &[], &[]).len(), 2);
        // The wake-up holds through its grace, the mark until its deadline.
        assert_eq!(waits.own_waits(at(6), Some(1), &[], &[]).len(), 2);
        assert_eq!(waits.own_waits(at(8), Some(1), &[], &[]).len(), 1);
        assert!(waits.own_waits(at(11), Some(1), &[], &[]).is_empty());
    }

    #[test]
    fn a_replaced_session_holds_nothing() {
        let mut waits = ThreadWaits::default();
        waits.set_native(
            1,
            vec![task("a", WaitTaskKind::Agent)],
            Some(at(5)),
            Vec::new(),
            at(0),
        );
        assert!(waits.own_waits(at(0), Some(2), &[], &[]).is_empty());
        waits.set_native(
            1,
            vec![task("a", WaitTaskKind::Agent)],
            None,
            Vec::new(),
            at(0),
        );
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
        waits.set_native(1, Vec::new(), None, Vec::new(), at(0));
        waits.mark(
            &["b9".into()],
            true,
            Some("the build".into()),
            at(30),
            Some(1),
            true,
        );
        waits.set_native(
            1,
            vec![task("b9", WaitTaskKind::Command)],
            None,
            Vec::new(),
            at(0),
        );
        let own = waits.own_waits(at(0), Some(1), &[], &[]);
        assert_eq!(own.len(), 1, "one wait, not two: {own:?}");
        assert!(matches!(
            &own[0],
            ThreadWait::Task { task: WaitTaskKind::Command, label: Some(label), .. } if label == "the build"
        ));
        // It is the harness's task now: it ends when the harness says so.
        waits.set_native(1, Vec::new(), None, Vec::new(), at(0));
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

    fn cron(id: &str, fires_at: Option<DateTime<Utc>>) -> NativeCron {
        NativeCron {
            job_id: id.into(),
            fires_at,
        }
    }

    #[test]
    fn a_cron_job_holds_the_session_but_is_not_a_wait() {
        let mut waits = ThreadWaits::default();
        waits.set_native(1, Vec::new(), None, vec![cron("j1", None)], at(0));
        assert!(waits.holds_session(1), "the idle reaper keeps the session");
        assert!(!waits.holds_session(2), "only for the session that has it");
        assert!(
            waits.own_waits(at(1), Some(1), &[], &[]).is_empty(),
            "the thread is not Waiting on a cron"
        );
        assert!(
            !waits.runs_waited_work(1),
            "a settings change is not refused over a cron"
        );
        assert_eq!(waits.crons_of(1), 1);
        // Claude reports the job gone (a CronDelete): the hold ends.
        waits.set_native(1, Vec::new(), None, Vec::new(), at(2));
        assert!(!waits.holds_session(1));
    }

    #[test]
    fn the_cron_hold_ends_at_its_ceiling_and_a_new_job_starts_it_again() {
        let mut waits = ThreadWaits::default();
        waits.set_native(1, Vec::new(), None, vec![cron("j1", None)], at(0));
        let ceiling = CRON_HOLD_CEILING.num_minutes();
        // The same job reported again later keeps its first time.
        waits.set_native(1, Vec::new(), None, vec![cron("j1", None)], at(60));
        waits.expire_crons(at(ceiling - 1));
        assert!(waits.holds_session(1));
        waits.expire_crons(at(ceiling));
        assert!(
            !waits.holds_session(1),
            "a forgotten /loop does not pin it forever"
        );
        assert!(waits.crons_past_ceiling(1));
        assert_eq!(
            waits.crons_of(1),
            1,
            "the job is still known, for the notice"
        );
        // A new job is a new request from the person or the agent.
        waits.set_native(
            1,
            Vec::new(),
            None,
            vec![cron("j1", None), cron("j2", None)],
            at(ceiling + 5),
        );
        assert!(waits.holds_session(1));
        assert!(!waits.crons_past_ceiling(1));
    }

    #[test]
    fn a_one_time_job_holds_until_shortly_after_it_was_due() {
        let mut waits = ThreadWaits::default();
        waits.set_native(1, Vec::new(), None, vec![cron("once", Some(at(30)))], at(0));
        waits.expire_crons(at(31));
        assert!(waits.holds_session(1), "within the grace it may still fire");
        waits.expire_crons(at(33));
        assert!(!waits.holds_session(1), "past it the job is spent");
        assert_eq!(waits.crons_of(1), 0);
    }

    #[test]
    fn stop_releases_the_waits_but_keeps_the_cron_hold() {
        let mut waits = ThreadWaits::default();
        waits.set_native(
            1,
            vec![task("a", WaitTaskKind::Agent)],
            Some(at(5)),
            vec![cron("j1", None)],
            at(0),
        );
        assert!(waits.runs_waited_work(1));
        assert!(waits.release(), "the agent and wake-up were released");
        assert!(!waits.runs_waited_work(1));
        assert!(
            waits.holds_session(1),
            "Stop is about waits; the scheduled job still keeps its session"
        );
        assert!(!waits.release(), "a cron alone is nothing Stop releases");
    }

    #[test]
    fn only_work_shown_as_waiting_counts_as_waited_work() {
        let mut waits = ThreadWaits::default();
        // A dev server (a plain background command) is not waited work.
        waits.set_native(
            1,
            vec![task("srv", WaitTaskKind::Command)],
            None,
            Vec::new(),
            at(0),
        );
        assert!(!waits.runs_waited_work(1));
        assert!(!waits.works_in_background(1));
        assert!(waits.holds_session(1), "it still keeps an idle session");
        // Once the agent marks it, the thread waits on it.
        waits.mark(&["srv".into()], true, None, at(60), Some(1), true);
        assert!(waits.runs_waited_work(1));
        assert!(waits.works_in_background(1));
        assert!(
            !waits.runs_waited_work(2),
            "only for the session that runs it"
        );
        // A wake-up dies with the process too.
        let mut waits = ThreadWaits::default();
        waits.set_native(1, Vec::new(), Some(at(5)), Vec::new(), at(0));
        assert!(waits.runs_waited_work(1));
        assert!(!waits.works_in_background(1), "a wake-up is no work yet");
    }

    /// A Stop ends the hold, not the work: whoever removes the thread's folder
    /// still hears of it, marked or not, until the harness reports it gone.
    #[test]
    fn released_work_still_runs_until_it_ends() {
        for kind in [WaitTaskKind::Agent, WaitTaskKind::Command] {
            let mut waits = ThreadWaits::default();
            waits.set_native(1, vec![task("t", kind)], None, Vec::new(), at(0));
            assert!(waits.still_runs(Some(1), at(0)));
            waits.release();
            assert!(!waits.runs_waited_work(1) && !waits.holds_session(1));
            assert!(waits.still_runs(Some(1), at(0)), "{kind:?}");
            assert!(
                !waits.still_runs(Some(2), at(0)),
                "it died with its session"
            );
            assert!(!waits.still_runs(None, at(0)));
            waits.set_native(1, Vec::new(), None, Vec::new(), at(1));
            assert!(!waits.still_runs(Some(1), at(1)));
        }
        // Released work the agent marks again holds the thread again.
        let mut waits = ThreadWaits::default();
        waits.set_native(
            1,
            vec![task("t", WaitTaskKind::Command)],
            None,
            Vec::new(),
            at(0),
        );
        waits.release();
        waits.mark(&["t".into()], true, None, at(30), Some(1), true);
        assert_eq!(waits.own_waits(at(1), Some(1), &[], &[]).len(), 1);
    }

    /// Work only the agent's word tells of counts to its deadline, or until
    /// the agent says it is over, released or not.
    #[test]
    fn a_released_mark_counts_until_its_deadline_or_its_clear() {
        let mut waits = ThreadWaits::default();
        let ids = ["build".to_owned()];
        waits.mark(&ids, true, Some("build".into()), at(30), None, false);
        assert!(waits.still_runs(None, at(1)));
        assert!(waits.release());
        assert!(waits.own_waits(at(1), None, &[], &[]).is_empty());
        assert!(waits.still_runs(None, at(1)));
        assert!(!waits.still_runs(None, at(31)));
        let cleared = waits.mark(&ids, false, None, at(30), None, false);
        assert_eq!(cleared.matched, ids);
        assert!(!waits.still_runs(None, at(1)));
    }
}
